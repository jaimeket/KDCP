//! The encoder's front end on the GPU (plan Phase 14, `frontend.wgsl`): crop, Lanczos3 resize,
//! placement, X'Y'Z' in 12 bits, ICT, 9/7 DWT and quantisation. Tier-1 reads the coefficients
//! straight from the GPU's buffer, which on unified memory is ordinary RAM: nothing is copied.
//!
//! The arithmetic is the CPU path's, but floats are summed in another order, so a few
//! coefficients differ by one step.

use std::sync::{Arc, Mutex, mpsc};

use bytemuck::{Pod, Zeroable};
use kdcp_image::Rgb16Image;
use kdcp_image::colour::XyzConverter;
use kdcp_image::fit::{FitParams, compute_placement};
use kdcp_image::place::FrameSettings;
use kdcp_image::resize::Taps;
use wgpu::util::DeviceExt;

use super::bind_entry;
use crate::native::Planes;
use crate::native::dwt::forward_1d;
use crate::native::layout::Orient;
use crate::native::quant::Step;
use crate::{Error, J2kParams, Result};

/// Smaller pictures would need the DWT's symmetric extension to fold more than once.
const MIN_SIDE: u32 = 512;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Frame {
    src_stride: u32,
    crop: [u32; 4],
    size: [u32; 2],
    visible: [u32; 4],
    scaled: [u32; 2],
    window_v: u32,
    window_h: u32,
    rows_v: u32,
    matrix: [[f32; 4]; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Level {
    width: u32,
    height: u32,
    stride: u32,
    plane: u32,
    low: [f32; 5],
    /// 1/step for LL, HL, LH; HH follows the high-pass taps.
    scale: [f32; 3],
    high: [f32; 4],
    hh: f32,
    _pad: [f32; 3],
}

/// Device and pipelines. Create once and share.
pub struct GpuFrontend {
    device: wgpu::Device,
    queue: wgpu::Queue,
    resize_v: wgpu::ComputePipeline,
    pixels: wgpu::ComputePipeline,
    dwt_v: wgpu::ComputePipeline,
    dwt_h: wgpu::ComputePipeline,
    pub adapter_name: String,
}

impl GpuFrontend {
    /// `None` without a GPU that shares its memory with the CPU.
    pub fn new() -> Option<Arc<Self>> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .ok()?;
        let info = adapter.get_info();
        let features = wgpu::Features::MAPPABLE_PRIMARY_BUFFERS;
        if info.device_type != wgpu::DeviceType::IntegratedGpu
            || !adapter.features().contains(features)
        {
            return None;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kdcp front end"),
            required_features: features,
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .ok()?;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("front end"),
            source: wgpu::ShaderSource::Wgsl(include_str!("frontend.wgsl").into()),
        });
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Some(Arc::new(GpuFrontend {
            resize_v: pipeline("resize_v"),
            pixels: pipeline("pixels"),
            dwt_v: pipeline("dwt_v"),
            dwt_h: pipeline("dwt_h"),
            adapter_name: info.name,
            device,
            queue,
        }))
    }

    /// Prepares for `source`-sized frames with these settings. `None` if the picture is not in
    /// the container or the container is too small.
    pub fn setup(
        self: &Arc<Self>,
        source: (u32, u32),
        settings: &FrameSettings,
        converter: &XyzConverter,
        params: &J2kParams,
    ) -> Option<Arc<Setup>> {
        let (crop_w, crop_h) = settings.crop.apply(source.0, source.1)?;
        let placement = compute_placement(&FitParams {
            source_width: crop_w,
            source_height: crop_h,
            ..settings.fit
        });
        let vis = placement.visible()?;
        let (w, h) = (placement.container_width, placement.container_height);
        let max = params.profile.max_size();
        if w.min(h) < MIN_SIDE || w > max.0 || h > max.1 {
            return None;
        }
        let vert = Taps::lanczos3(crop_h, placement.scaled_height);
        let horiz = Taps::lanczos3(crop_w, placement.scaled_width);
        let init = |label, contents: &[u8], usage| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents,
                    usage,
                })
        };
        let (uniform, storage) = (wgpu::BufferUsages::UNIFORM, wgpu::BufferUsages::STORAGE);
        let frame = Frame {
            src_stride: source.0,
            crop: [settings.crop.left, settings.crop.top, crop_w, crop_h],
            size: [w, h],
            visible: [vis.container_x, vis.container_y, vis.width, vis.height],
            scaled: [vis.scaled_x, vis.scaled_y],
            window_v: vert.window() as u32,
            window_h: horiz.window() as u32,
            rows_v: placement.scaled_height,
            matrix: converter.matrix().map(|r| [r[0], r[1], r[2], 0.0]),
        };
        let starts: Vec<u32> = vert.starts().chain(horiz.starts()).collect();
        let weights = [vert.weights(), horiz.weights()].concat();

        let (low, high) = taps();
        let count = params.profile.decomposition_levels() as u32;
        let (mut lw, mut lh) = (w, h);
        let mut sizes = Vec::new();
        let levels = (1..=count)
            .map(|n| {
                let inverse = |o| (1.0 / Step::for_band(n, o, 12).delta(12)) as f32;
                let level = Level {
                    width: lw,
                    height: lh,
                    stride: w,
                    plane: w * h,
                    low,
                    scale: [
                        if n == count { inverse(Orient::Ll) } else { 1.0 },
                        inverse(Orient::Hl),
                        inverse(Orient::Lh),
                    ],
                    high,
                    hh: inverse(Orient::Hh),
                    _pad: [0.0; 3],
                };
                sizes.push((lw, lh));
                (lw, lh) = (lw.div_ceil(2), lh.div_ceil(2));
                init("level", bytemuck::bytes_of(&level), uniform)
            })
            .collect();
        Some(Arc::new(Setup {
            frame: init("frame", bytemuck::bytes_of(&frame), uniform),
            weights: init("weights", bytemuck::cast_slice(&weights), storage),
            starts: init("starts", bytemuck::cast_slice(&starts), storage),
            linear: init("linear", bytemuck::cast_slice(converter.linear()), storage),
            levels,
            sizes,
            source,
            crop_w,
            rows: vis.height,
            slots: Mutex::default(),
            gpu: self.clone(),
        }))
    }
}

/// The lifting DWT's impulse responses, by distance from the centre.
fn taps() -> ([f32; 5], [f32; 4]) {
    let response = |at: usize, out: usize| {
        let (mut x, mut y) = ([0.0; 32], [0.0; 32]);
        x[at] = 1.0;
        forward_1d(&mut x, &mut y);
        y[out]
    };
    (
        std::array::from_fn(|d| response(16 + d, 8)),
        std::array::from_fn(|d| response(17 + d, 16 + 8)),
    )
}

/// Everything that stays the same from frame to frame, and the buffers frames take turns with.
pub struct Setup {
    gpu: Arc<GpuFrontend>,
    frame: wgpu::Buffer,
    weights: wgpu::Buffer,
    starts: wgpu::Buffer,
    linear: wgpu::Buffer,
    levels: Vec<wgpu::Buffer>,
    sizes: Vec<(u32, u32)>,
    source: (u32, u32),
    crop_w: u32,
    rows: u32,
    slots: Mutex<Vec<Slot>>,
}

/// One frame's buffers.
#[derive(Debug)]
struct Slot {
    /// Mapped for writing while the slot is free.
    src: wgpu::Buffer,
    /// The coefficients; mapped for reading while [`Planes`] holds the slot.
    planes: wgpu::Buffer,
    pixels: [wgpu::BindGroup; 2],
    /// Vertical and horizontal pass of each level.
    levels: Vec<[wgpu::BindGroup; 2]>,
}

/// A frame the GPU is working on.
pub struct Pending {
    setup: Arc<Setup>,
    slot: Slot,
    submission: wgpu::SubmissionIndex,
    mapped: mpsc::Receiver<std::result::Result<(), wgpu::BufferAsyncError>>,
}

impl Setup {
    fn slot(&self) -> Slot {
        if let Some(s) = self.slots.lock().expect("slots").pop() {
            return s;
        }
        let d = &self.gpu.device;
        let buffer = |label, size: u64, usage, mapped_at_creation| {
            d.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::STORAGE,
                mapped_at_creation,
            })
        };
        let none = wgpu::BufferUsages::empty();
        let (w, h) = self.sizes[0];
        let area = w as u64 * h as u64;
        // One pixel more than the frame, for the shader's two-word reads.
        let bytes = (self.source.0 as u64 * self.source.1 as u64 * 6 + 8).next_multiple_of(8);
        let src = buffer("source", bytes, wgpu::BufferUsages::MAP_WRITE, true);
        let mid = buffer(
            "mid",
            self.crop_w as u64 * self.rows as u64 * 12,
            none,
            false,
        );
        let planes = buffer("planes", area * 12, wgpu::BufferUsages::MAP_READ, false);
        let scratch = buffer("scratch", area * 12, none, false);
        let bind = |p: &wgpu::ComputePipeline, buffers: &[(u32, &wgpu::Buffer)]| {
            let entries: Vec<_> = buffers.iter().map(|(i, b)| bind_entry(*i, b)).collect();
            d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &p.get_bind_group_layout(0),
                entries: &entries,
            })
        };
        let common = [(0, &self.frame), (3, &self.weights), (4, &self.starts)];
        let with = |more: &[(u32, &wgpu::Buffer)]| {
            bind(
                if more.len() == 2 {
                    &self.gpu.resize_v
                } else {
                    &self.gpu.pixels
                },
                &[&common, more].concat(),
            )
        };
        Slot {
            pixels: [
                with(&[(1, &src), (2, &mid)]),
                with(&[(2, &mid), (5, &self.linear), (6, &planes)]),
            ],
            levels: self
                .levels
                .iter()
                .map(|l| {
                    [
                        bind(&self.gpu.dwt_v, &[(0, l), (1, &planes), (2, &scratch)]),
                        bind(&self.gpu.dwt_h, &[(0, l), (1, &scratch), (2, &planes)]),
                    ]
                })
                .collect(),
            src,
            planes,
        }
    }

    /// Starts one frame, which must have the size this was set up for.
    pub fn submit(self: &Arc<Self>, image: &Rgb16Image) -> Result<Pending> {
        if (image.width(), image.height()) != self.source {
            return Err(gpu_error("the frame's size changed"));
        }
        let slot = self.slot();
        let bytes: &[u8] = bytemuck::cast_slice(image.data());
        // Copies go in multiples of 4 bytes; the buffer is longer than the frame.
        let whole = bytes.len() & !3;
        {
            let mut view = slot
                .src
                .slice(..)
                .get_mapped_range_mut()
                .map_err(gpu_error)?;
            view.slice(..whole).copy_from_slice(&bytes[..whole]);
            if whole < bytes.len() {
                let last = [bytes[whole], bytes[whole + 1], 0, 0];
                view.slice(whole..whole + 4).copy_from_slice(&last);
            }
        }
        slot.src.unmap();
        let g = &self.gpu;
        let mut enc = g.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            let mut run = |p, b, x: u32, y: u32, z| {
                pass.set_pipeline(p);
                pass.set_bind_group(0, b, &[]);
                pass.dispatch_workgroups(x.div_ceil(32), y.div_ceil(2), z);
            };
            let (w, h) = self.sizes[0];
            run(&g.resize_v, &slot.pixels[0], self.crop_w, self.rows, 1);
            run(&g.pixels, &slot.pixels[1], w, h, 1);
            for ([v, hz], &(w, h)) in slot.levels.iter().zip(&self.sizes) {
                run(&g.dwt_v, v, w, h.div_ceil(2), 3);
                run(&g.dwt_h, hz, w.div_ceil(2), h, 3);
            }
        }
        let submission = g.queue.submit([enc.finish()]);
        let (tx, mapped) = mpsc::channel();
        let tx2 = tx.clone();
        slot.planes
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| drop(tx.send(r)));
        slot.src
            .slice(..)
            .map_async(wgpu::MapMode::Write, move |r| drop(tx2.send(r)));
        Ok(Pending {
            setup: self.clone(),
            slot,
            submission,
            mapped,
        })
    }
}

impl Pending {
    /// Waits for the frame's coefficients.
    pub fn finish(self) -> Result<Planes> {
        self.setup
            .gpu
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(self.submission),
                timeout: None,
            })
            .map_err(gpu_error)?;
        for _ in 0..2 {
            self.mapped.recv().map_err(gpu_error)?.map_err(gpu_error)?;
        }
        let view = self.slot.planes.slice(..).get_mapped_range();
        let (w, h) = self.setup.sizes[0];
        let mapped = Mapped {
            view: Some(view.map_err(gpu_error)?),
            slot: Some(self.slot),
            setup: self.setup,
        };
        Ok(Planes::from_gpu(w as usize, h as usize, mapped))
    }
}

fn gpu_error(e: impl std::fmt::Display) -> Error {
    Error::Gpu(e.to_string())
}

/// Coefficients in a mapped GPU buffer. Dropping it frees the buffers for another frame.
pub(crate) struct Mapped {
    view: Option<wgpu::BufferView>,
    slot: Option<Slot>,
    setup: Arc<Setup>,
}

impl Mapped {
    pub fn data(&self) -> &[f32] {
        bytemuck::cast_slice(self.view.as_ref().expect("mapped until dropped"))
    }
}

impl std::fmt::Debug for Mapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mapped").finish_non_exhaustive()
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        self.view = None; // before the buffer is unmapped
        if let (Some(slot), Ok(mut slots)) = (self.slot.take(), self.setup.slots.lock()) {
            slot.planes.unmap();
            slots.push(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::NativeEncoder;
    use crate::{J2kDecoder, J2kEncoder, OpenJpeg};
    use kdcp_core::FrameRate;
    use kdcp_image::fit::FitMode;
    use kdcp_image::place::process_frame;
    use kdcp_image::{Crop, Xyz12Image};

    fn source(w: u32, h: u32) -> Rgb16Image {
        let mut noise = 1u32;
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let wave = ((x as f64 / 23.0).sin() * (y as f64 / 17.0).cos() + 1.0) * 24_000.0;
                let v = wave as u32 + (noise >> 20);
                data.extend([v, v * 3 / 4 + x * 4, 50_000 - v / 2].map(|v| v as u16));
            }
        }
        Rgb16Image::from_vec(w, h, data).unwrap()
    }

    fn psnr(a: &Xyz12Image, b: &Xyz12Image) -> f64 {
        let pairs = a.data().iter().zip(b.data());
        let sum: f64 = pairs.map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum();
        10.0 * (4095f64.powi(2) / (sum / a.data().len() as f64)).log10()
    }

    /// Plan Phase 14's limits: PSNR within 0.02 dB and size within 0.5% of the CPU's.
    #[test]
    fn matches_the_cpu_front_end() {
        let Some(gpu) = GpuFrontend::new() else {
            eprintln!("SKIP: no GPU with shared memory");
            return;
        };
        let crop = Crop {
            left: 3,
            right: 8,
            top: 5,
            bottom: 2,
        };
        // Odd sizes and crops; pillarboxed, overhanging, shrunk and small in the container.
        for (size, crop, container, mode) in [
            ((1277, 719), crop, (1998, 1080), FitMode::Fit),
            ((1280, 534), Crop::default(), (2048, 858), FitMode::Fill),
            ((2200, 900), crop, (1501, 811), FitMode::custom(90.0)),
        ] {
            let img = source(size.0, size.1);
            let settings = FrameSettings {
                crop,
                fit: FitParams {
                    offset_x: 30.0,
                    ..FitParams::new((0, 0), container, mode)
                },
            };
            let conv = XyzConverter::new(&Default::default());
            for params in [
                J2kParams::cinema_2k(200, FrameRate::FPS_24),
                J2kParams::cinema_4k(200, FrameRate::FPS_24),
            ] {
                let setup = gpu.setup(size, &settings, &conv, &params).unwrap();
                let xyz = process_frame(&img, &settings, &conv).unwrap();
                let cpu = NativeEncoder::new().encode(&xyz, &params).unwrap();
                // Two frames at once, then a reused buffer: all the same.
                let (a, b) = (setup.submit(&img).unwrap(), setup.submit(&img).unwrap());
                let encode = |p: Pending| {
                    let planes = p.finish().unwrap();
                    NativeEncoder::new().encode_planes(&planes, &params)
                };
                let ours = encode(a).unwrap();
                assert_eq!(encode(b).unwrap(), ours);
                assert_eq!(encode(setup.submit(&img).unwrap()).unwrap(), ours);
                let [p, q] = [&cpu, &ours].map(|s| psnr(&xyz, &OpenJpeg.decode(s, 0).unwrap()));
                assert!((p - q).abs() < 0.02, "{size:?}: {p} and {q} dB");
                let ratio = ours.len() as f64 / cpu.len() as f64;
                assert!((ratio - 1.0).abs() < 0.005, "{size:?}: size × {ratio}");
            }
        }
        let small = FrameSettings {
            crop,
            fit: FitParams::new((0, 0), (300, 200), FitMode::Fit),
        };
        let conv = XyzConverter::new(&Default::default());
        let params = J2kParams::cinema_2k(200, FrameRate::FPS_24);
        assert!(gpu.setup((1280, 720), &small, &conv, &params).is_none());
    }
}
