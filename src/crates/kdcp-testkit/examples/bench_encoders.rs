//! JPEG2000 encoder benchmark on real footage (Phase 2.5, see GPUa.md).
//!
//! ```text
//! cargo run --release -p kdcp-testkit --example bench_encoders -- \
//!     --media ~/.local/kdcp-tools/media/tears_of_steel_1080p.mov \
//!     [--frames 48] [--res 2k|4k] [--container scope|flat] [--mbps 150] [--encoders openjpeg]
//!     [--spots 0.15,0.45,0.75] [--in-order] [--quality maximum|standard|high]
//! ```
//!
//! `--spots` sets where the runs of consecutive frames start (fractions of the duration);
//! `--spots 0.3 --frames 192 --in-order` gives one long stretch with scene cuts, scheduled like
//! the real pipeline (workers take the next frame in order, so neighbouring frames are in
//! flight together). Without `--in-order` each run is a plain `par_iter`.
//!
//! Decodes frames from three points in the film once, converts them to 12-bit X'Y'Z' exactly
//! as the pipeline will (crop → fit → resize → place → colour), then for each encoder:
//! encodes every frame on all cores (rayon, one frame per task), and reports throughput,
//! average codestream size, and PSNR of the decoded result against the input X'Y'Z'.
//! Prints a Markdown table row ready to paste into GPUa.md.

use std::path::PathBuf;
use std::time::Instant;

use kdcp_core::FrameRate;
use kdcp_image::colour::{ColourConversion, XyzConverter};
use kdcp_image::fit::{FitMode, FitParams};
use kdcp_image::place::{FrameSettings, process_frame};
use kdcp_image::{Crop, Xyz12Image};
use kdcp_j2k::inspect::{dci_violations, parse};
use kdcp_j2k::{J2kDecoder, J2kEncoder, J2kParams, OpenJpeg};
use kdcp_media::{KetkinoBackend, MediaBackend, StreamSelection};
use rayon::prelude::*;

struct Args {
    media: PathBuf,
    frames: usize,
    four_k: bool,
    scope: bool,
    mbps: u32,
    encoders: Vec<String>,
    /// Repeat the timed encode this many times (for profiling with `sample`/Instruments).
    repeat: usize,
    spots: Vec<f64>,
    in_order: bool,
    quality: kdcp_j2k::Quality,
}

fn args() -> Args {
    let mut a = Args {
        media: PathBuf::new(),
        frames: 48,
        four_k: false,
        scope: true,
        mbps: 150,
        encoders: vec!["openjpeg".into()],
        repeat: 1,
        spots: vec![0.15, 0.45, 0.75],
        in_order: false,
        quality: kdcp_j2k::Quality::Maximum,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().unwrap_or_else(|| panic!("{k} needs a value"));
        match k.as_str() {
            "--media" => a.media = PathBuf::from(v()),
            "--frames" => a.frames = v().parse().expect("frames"),
            "--res" => a.four_k = v().eq_ignore_ascii_case("4k"),
            "--container" => a.scope = v().eq_ignore_ascii_case("scope"),
            "--mbps" => a.mbps = v().parse().expect("mbps"),
            "--encoders" => a.encoders = v().split(',').map(str::to_string).collect(),
            "--repeat" => a.repeat = v().parse().expect("repeat"),
            "--spots" => a.spots = v().split(',').map(|f| f.parse().expect("spots")).collect(),
            "--in-order" => a.in_order = true,
            "--quality" => {
                a.quality = match v().to_ascii_lowercase().as_str() {
                    "maximum" => kdcp_j2k::Quality::Maximum,
                    "standard" => kdcp_j2k::Quality::Standard,
                    "high" => kdcp_j2k::Quality::High,
                    q => panic!("unknown quality {q}"),
                }
            }
            other => panic!("unknown argument {other}"),
        }
    }
    assert!(a.media.is_file(), "--media must point to a video file");
    a
}

fn encoder(name: &str) -> Box<dyn J2kEncoder> {
    match name {
        "openjpeg" => Box::new(OpenJpeg),
        "native" => Box::new(kdcp_j2k::native::NativeEncoder::new()),
        "gpu" => {
            let g = kdcp_j2k::gpu::GpuEncoder::new().expect("no GPU adapter");
            eprintln!("gpu: {}", g.adapter_name());
            Box::new(g)
        }
        other => panic!("unknown encoder {other} (available: openjpeg, native, gpu)"),
    }
}

fn main() {
    let a = args();
    let container = match (a.four_k, a.scope) {
        (false, true) => (2048, 858),
        (false, false) => (1998, 1080),
        (true, true) => (4096, 1716),
        (true, false) => (3996, 2160),
    };
    let fps = FrameRate::FPS_24;
    let mut params = if a.four_k {
        J2kParams::cinema_4k(a.mbps, fps)
    } else {
        J2kParams::cinema_2k(a.mbps, fps)
    };
    params.quality = a.quality;

    // 1. Decode and convert frames from the spots (default three: dark, bright, detailed).
    let t = Instant::now();
    let mut src = KetkinoBackend
        .open(
            &a.media,
            StreamSelection {
                video: true,
                audio: None,
            },
        )
        .expect("open media");
    let duration = src.info().duration_seconds.unwrap_or(600.0);
    let starts: Vec<f64> = a.spots.iter().map(|f| duration * f).collect();
    let per_spot = a.frames.div_ceil(starts.len());
    let settings = FrameSettings {
        crop: Crop::default(),
        fit: FitParams::new(
            (0, 0),
            container,
            if a.scope { FitMode::Fill } else { FitMode::Fit },
        ),
    };
    let converter = XyzConverter::new(&ColourConversion::REC709);
    let mut frames: Vec<Xyz12Image> = Vec::with_capacity(a.frames);
    // Frames come in runs of consecutive frames (one per spot). Encoding is done run by
    // run, like a real encode where parallel workers handle neighbouring frames.
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    for start in starts {
        src.seek(start).expect("seek");
        let mut raw = Vec::new();
        while raw.len() < per_spot && frames.len() + raw.len() < a.frames {
            raw.push(
                src.next_video()
                    .expect("decode")
                    .expect("enough frames")
                    .image,
            );
        }
        let first = frames.len();
        frames.extend(
            raw.par_iter()
                .map(|f| process_frame(f, &settings, &converter).expect("process"))
                .collect::<Vec<_>>(),
        );
        runs.push(first..frames.len());
    }
    eprintln!(
        "prepared {} frames {}×{} in {:.1?} ({})",
        frames.len(),
        container.0,
        container.1,
        t.elapsed(),
        a.media.file_name().unwrap().to_string_lossy()
    );

    // 2. Each encoder: warm up, then time an all-core batch.
    let budget = params.max_codestream_bytes();
    for name in &a.encoders {
        let enc = encoder(name);
        let _ = enc.encode(&frames[0], &params).expect("warm-up");
        let t = Instant::now();
        let mut encoded = Vec::new();
        for _ in 0..a.repeat {
            encoded = Vec::with_capacity(frames.len());
            for run in &runs {
                let run = &frames[run.clone()];
                let part: Vec<Vec<u8>> = if a.in_order {
                    in_order(run, |f| enc.encode(f, &params).expect("encode"))
                } else {
                    run.par_iter()
                        .map(|f| enc.encode(f, &params).expect("encode"))
                        .collect()
                };
                encoded.extend(part);
            }
        }
        let secs = t.elapsed().as_secs_f64();
        let throughput = (frames.len() * a.repeat) as f64 / secs;

        // 3. Conformance and quality (not timed).
        let mut violations = 0;
        let mut first: Option<String> = None;
        for cs in &encoded {
            let v = dci_violations(&parse(cs).expect("parse"), &params);
            violations += v.len();
            if first.is_none() {
                first = v.into_iter().next();
            }
        }
        if let Some(v) = first {
            eprintln!("{name}: first DCI violation: {v}");
        }
        let psnr: f64 = encoded
            .par_iter()
            .zip(&frames)
            .map(|(cs, orig)| psnr_12bit(&OpenJpeg.decode(cs, 0).expect("decode"), orig))
            .sum::<f64>()
            / frames.len() as f64;
        let avg_kb =
            encoded.iter().map(Vec::len).sum::<usize>() as f64 / frames.len() as f64 / 1024.0;
        let max_kb = encoded.iter().map(Vec::len).max().unwrap_or(0) as f64 / 1024.0;
        println!(
            "| {} | {name} | {} | {} {}×{} | {} | **{throughput:.1}** | {:.0}/{:.0} KB (budget {:.0}), PSNR {psnr:.2} dB, {violations} DCI violations, {} frames |",
            today(),
            a.media.file_stem().unwrap().to_string_lossy(),
            if a.four_k { "4K" } else { "2K" },
            container.0,
            container.1,
            a.mbps,
            avg_kb,
            max_kb,
            budget as f64 / 1024.0,
            frames.len(),
        );
    }
}

/// Like the pipeline's workers: one task per thread, each taking the next frame in order.
fn in_order<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    rayon::scope(|s| {
        for _ in 0..rayon::current_num_threads() {
            s.spawn(|_| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    out.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    out.into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("every frame encoded"))
        .collect()
}

/// PSNR over all three components, 12-bit peak.
fn psnr_12bit(a: &Xyz12Image, b: &Xyz12Image) -> f64 {
    let mse = a
        .data()
        .iter()
        .zip(b.data())
        .map(|(&x, &y)| (x as f64 - y as f64).powi(2))
        .sum::<f64>()
        / a.data().len() as f64;
    if mse == 0.0 {
        99.0
    } else {
        10.0 * (4095.0f64.powi(2) / mse).log10()
    }
}

fn today() -> String {
    let (y, m, d, ..) = kdcp_core::Timestamp::now().to_utc();
    format!("{y:04}-{m:02}-{d:02}")
}
