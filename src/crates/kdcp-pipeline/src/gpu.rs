//! The encoder's front end on the GPU, for DCP pictures (plan Phase 14). See [`FrontEnd`].
//!
//! Frames with a fade or burnt-in subtitles, black frames and IMFs keep the CPU front end. If the
//! GPU fails, the rest of the job does too: a make never fails because of the GPU.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crossbeam_channel::{Receiver, Sender, bounded};
use kdcp_image::colour::XyzConverter;
use kdcp_image::place::FrameSettings;
use kdcp_image::{Rgb16Image, Xyz12Image};
use kdcp_j2k::gpu::frontend::{GpuFrontend, Setup};
use kdcp_j2k::native::{NativeEncoder, Planes};
use kdcp_j2k::{J2kEncoder, J2kParams};

/// Frames on the GPU at a time: one it works on, one waiting, one being read or written.
const IN_FLIGHT: usize = 3;

/// What prepares the picture for the encoder: resize, colour and wavelet transform.
/// `KDCP_J2K_FRONTEND=auto|gpu|cpu` overrides it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrontEnd {
    /// The GPU, if a short test says it is faster than this computer's CPU.
    #[default]
    Auto,
    /// The GPU, if there is a suitable one.
    Gpu,
    Cpu,
}

impl FrontEnd {
    pub const ALL: [FrontEnd; 3] = [FrontEnd::Auto, FrontEnd::Gpu, FrontEnd::Cpu];

    pub fn name(self) -> &'static str {
        match self {
            FrontEnd::Auto => "auto",
            FrontEnd::Gpu => "gpu",
            FrontEnd::Cpu => "cpu",
        }
    }

    /// The one called `name`; Auto for anything else.
    pub fn from_name(name: &str) -> Self {
        let named = |f: &FrontEnd| f.name() == name;
        Self::ALL.into_iter().find(named).unwrap_or_default()
    }
}

/// The device, made on first use.
fn device() -> Option<&'static Arc<GpuFrontend>> {
    static GPU: OnceLock<Option<Arc<GpuFrontend>>> = OnceLock::new();
    GPU.get_or_init(GpuFrontend::new).as_ref()
}

/// Whether the GPU is worth using, from a few synthetic frames (about 0.2 s, once).
///
/// With `c` cores, front end `f` and the rest of the encode `e` (one core's time per frame), the
/// CPU alone makes a frame every `(f + e) / c`, and the GPU must not be slower than that. `e` is
/// at least `2f` in practice (GPUa.md, round 4).
fn worth_it(gpu: &Arc<GpuFrontend>) -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        let Some((gpu_ms, cpu_ms)) = measure(gpu) else {
            return false;
        };
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let worth_it = gpu_ms < 3.0 * cpu_ms / cores as f64;
        tracing::info!(
            "picture preparation: GPU {gpu_ms:.1} ms, CPU {cpu_ms:.1} ms on one of {cores} cores"
        );
        worth_it
    })
}

/// Milliseconds per 2K frame on the GPU and on one core: the best of three, so that other
/// programs disturb it less.
fn measure(gpu: &Arc<GpuFrontend>) -> Option<(f64, f64)> {
    use kdcp_image::fit::{FitMode, FitParams};
    let size = (1920, 1080);
    let data = (0..size.0 * size.1 * 3).map(|i: u32| (i.wrapping_mul(40_503) >> 8) as u16);
    let image = Rgb16Image::from_vec(size.0, size.1, data.collect()).ok()?;
    let settings = FrameSettings {
        crop: Default::default(),
        fit: FitParams::new(size, (2048, 1080), FitMode::Fill),
    };
    let converter = XyzConverter::new(&Default::default());
    let params = J2kParams::cinema_2k(250, kdcp_core::FrameRate::FPS_24);
    let setup = gpu.setup(size, &settings, &converter, &params)?;
    let best = |run: &mut dyn FnMut() -> Option<()>| {
        let mut best = f64::INFINITY;
        for _ in 0..3 {
            let t = std::time::Instant::now();
            run()?;
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        Some(best)
    };
    let gpu_ms = best(&mut || {
        let pending: Vec<_> = (0..3).map(|_| setup.submit(&image)).collect();
        for p in pending {
            p.ok()?.finish().ok()?;
        }
        Some(())
    })? / 3.0;
    let one_core = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .ok()?;
    let cpu_ms = best(&mut || {
        one_core.install(|| {
            let xyz = kdcp_image::place::process_frame(&image, &settings, &converter).ok()?;
            Planes::new(&xyz, &params).ok().map(drop)
        })
    })?;
    Some((gpu_ms, cpu_ms))
}

/// One make's GPU front end.
pub(crate) struct GpuStage {
    device: Arc<GpuFrontend>,
    /// Encodes the CPU's frames too, so all share one rate-control hint.
    encoder: NativeEncoder,
    failed: AtomicBool,
    /// Holds a token for each frame on the GPU.
    in_flight: (Sender<()>, Receiver<()>),
}

/// What the GPU needs for one piece of content: made for its first frame, `None` if the GPU
/// can't do it.
pub(crate) type PieceSetup = OnceLock<Option<Arc<Setup>>>;

impl GpuStage {
    /// `None` if the CPU is to prepare the picture: by choice, without a suitable GPU, or for
    /// another encoder than ours.
    pub fn new(front_end: FrontEnd, encoder_name: &str) -> Option<Self> {
        let front_end =
            std::env::var("KDCP_J2K_FRONTEND").map_or(front_end, |v| FrontEnd::from_name(&v));
        if front_end == FrontEnd::Cpu || encoder_name != kdcp_j2k::EncoderKind::Native.name() {
            return None;
        }
        let Some(device) = device().filter(|d| !d.failed()) else {
            tracing::info!("no suitable GPU: the CPU prepares the picture");
            return None;
        };
        if front_end == FrontEnd::Auto && !worth_it(device) {
            return None;
        }
        tracing::info!("picture preparation on {}", device.adapter_name);
        Some(Self::on(device.clone()))
    }

    fn on(device: Arc<GpuFrontend>) -> Self {
        GpuStage {
            device,
            encoder: NativeEncoder::new(),
            failed: AtomicBool::new(false),
            in_flight: bounded(IN_FLIGHT),
        }
    }

    /// Workers to add to the usual ones, since some only wait for the GPU.
    pub const EXTRA_WORKERS: usize = IN_FLIGHT;

    /// Whether the GPU failed: later frames came from the CPU.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    /// Encodes a frame the CPU prepared.
    pub fn encode_xyz(&self, image: &Xyz12Image, params: &J2kParams) -> kdcp_j2k::Result<Vec<u8>> {
        self.encoder.encode(image, params)
    }

    /// Prepares `image` on the GPU and encodes it. `None`: the CPU has to do it.
    pub fn encode(
        &self,
        piece: &PieceSetup,
        image: &Rgb16Image,
        settings: &FrameSettings,
        converter: &XyzConverter,
        params: &J2kParams,
    ) -> Option<kdcp_j2k::Result<Vec<u8>>> {
        if self.failed() {
            return None;
        }
        let size = (image.width(), image.height());
        let setup = piece
            .get_or_init(|| self.device.setup(size, settings, converter, params))
            .as_ref()
            .filter(|s| s.source() == size)?;
        match self.planes(setup, image) {
            Ok(planes) => Some(self.encoder.encode_planes(&planes, params)),
            Err(e) => {
                if !self.failed.swap(true, Ordering::Relaxed) {
                    tracing::warn!("{e}; the CPU prepares the rest of the picture");
                }
                None
            }
        }
    }

    fn planes(&self, setup: &Arc<Setup>, image: &Rgb16Image) -> kdcp_j2k::Result<Planes> {
        self.in_flight.0.send(()).expect("we hold the receiver");
        let planes = setup.submit(image).and_then(|p| p.finish());
        self.in_flight.1.recv().expect("our own token");
        planes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kdcp_image::fit::{FitMode, FitParams};

    #[test]
    fn names_round_trip() {
        for f in FrontEnd::ALL {
            assert_eq!(FrontEnd::from_name(f.name()), f);
        }
        assert_eq!(FrontEnd::from_name("probe"), FrontEnd::Auto);
    }

    /// A GPU error neither panics nor fails the frame: the caller is told to use the CPU.
    #[test]
    fn a_failing_gpu_hands_over_to_the_cpu() {
        let Some(device) = GpuFrontend::new() else {
            eprintln!("SKIP: no GPU with shared memory");
            return;
        };
        let (gpu_ms, cpu_ms) = measure(&device).unwrap();
        assert!(gpu_ms > 0.0 && cpu_ms > 0.0);
        let stage = GpuStage::on(device.clone());
        let piece = PieceSetup::new();
        let settings = FrameSettings {
            crop: Default::default(),
            fit: FitParams::new((0, 0), (1998, 1080), FitMode::Fit),
        };
        let converter = XyzConverter::new(&Default::default());
        let params = J2kParams::cinema_2k(100, kdcp_core::FrameRate::FPS_24);
        let encode = |w, h| {
            let image = Rgb16Image::new(w, h);
            stage.encode(&piece, &image, &settings, &converter, &params)
        };
        assert!(encode(1280, 720).unwrap().is_ok());
        assert!(encode(640, 360).is_none(), "another size than the piece's");
        assert!(!stage.failed());
        device.break_for_test();
        assert!(encode(1280, 720).is_none());
        assert!(stage.failed() && device.failed());
        assert!(encode(1280, 720).is_none(), "and stays off");
    }
}
