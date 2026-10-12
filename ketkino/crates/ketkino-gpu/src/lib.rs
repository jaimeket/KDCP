//! GPU conversion with wgpu compute (Metal on macOS).
//!
//! The CPU code in `ketkino-scale` is the reference: results agree within one 16-bit code value
//! (ketkino.md §9 K2). Planes are read from textures: CPU frames are uploaded, and VideoToolbox
//! frames (`FrameData::Surface`) are imported without a copy. Output goes back to the CPU
//! ([`GpuConverter::convert`]) or stays on the GPU as a texture ([`GpuConverter::convert_to_texture`]).

use bytemuck::{Pod, Zeroable};
use ketkino_core::{ColourInfo, ColourMatrix, ColourRange, Error, FrameData, PixelFormat, Plane, Planes, Result, VideoFrame};
use ketkino_scale::{ChromaSiting, ConvertOptions, yuv_coeffs};
use wgpu::util::DeviceExt;

#[cfg(target_os = "macos")]
mod surface;
#[cfg(target_os = "macos")]
pub use surface::{PendingDraw, Placement};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    w: u32,
    h: u32,
    ssx: u32,
    ssy: u32,
    shift: u32,
    wide: u32,
    biplanar: u32,
    siting: u32,
    cw: u32,
    ch: u32,
    out_fmt: u32,
    identity: u32,
    out_stride: u32,
    grey: u32,
    float_src: u32,
    pad0: u32,
    y_off: f32,
    y_scale: f32,
    c_off: f32,
    c_scale: f32,
    rv: f32,
    gu: f32,
    gv: f32,
    bu: f32,
    peak: f32,
    pad1: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ResampleParams {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    n: u32,
    mode: u32,
    mid_w: u32,
    x0: u32,
    scale: f32,
    y0: u32,
    pad1: [u32; 2],
}

struct GpuTaps {
    n: usize,
    /// The same weights tap-major (`k * dst + x`), for the horizontal pass.
    weights_t: wgpu::Buffer,
    first: wgpu::Buffer,
    weights: wgpu::Buffer,
}

/// GPU timestamps per compute pass, printed when `KETKINO_GPU_TIMING` is set.
struct Profiler {
    set: wgpu::QuerySet,
    labels: Vec<String>,
}

impl Profiler {
    fn new(device: &wgpu::Device) -> Option<Self> {
        if std::env::var_os("KETKINO_GPU_TIMING").is_none() || !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let set = device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("timing"), ty: wgpu::QueryType::Timestamp, count: 64 });
        Some(Profiler { set, labels: Vec::new() })
    }

    fn writes(&mut self, label: &str) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        let i = self.labels.len() as u32 * 2;
        if i + 2 > 64 {
            return None;
        }
        self.labels.push(label.to_string());
        Some(wgpu::ComputePassTimestampWrites { query_set: &self.set, beginning_of_pass_write_index: Some(i), end_of_pass_write_index: Some(i + 1) })
    }

    /// Records the readout; call [`print`](Self::print) after the work has finished.
    fn resolve(&self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder) -> wgpu::Buffer {
        let n = self.labels.len() as u32 * 2;
        let size = (n as u64 * 8).max(8);
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timing"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timing read"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.resolve_query_set(&self.set, 0..n, &resolve, 0);
        enc.copy_buffer_to_buffer(&resolve, 0, &read, 0, size);
        read
    }

    fn print(&self, device: &wgpu::Device, queue: &wgpu::Queue, read: &wgpu::Buffer) {
        read.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        let Ok(data) = read.slice(..).get_mapped_range() else { return };
        let t: &[u64] = bytemuck::cast_slice(&data);
        let period = queue.get_timestamp_period() as f64;
        let mut line = String::from("gpu passes:");
        let mut total = 0.0;
        for (i, l) in self.labels.iter().enumerate() {
            let ms = t[2 * i + 1].saturating_sub(t[2 * i]) as f64 * period / 1e6;
            total += ms;
            line.push_str(&format!(" {l} {ms:.2}"));
        }
        eprintln!("{line} | total {total:.2} ms");
    }
}

/// Resampled planes (code values as f32) at the output size.
struct FloatPlanes {
    y: wgpu::Buffer,
    u: wgpu::Buffer,
    v: wgpu::Buffer,
}

/// The planes of one frame, as textures on the GPU.
struct Source {
    y: wgpu::Texture,
    u: wgpu::Texture,
    v: wgpu::Texture,
}

/// A GPU context with the conversion pipelines compiled. Create once and reuse.
pub struct GpuConverter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    to_buffer: wgpu::ComputePipeline,
    to_texture: wgpu::ComputePipeline,
    /// 4:2:0 sources: a 2x2 block per invocation, sharing chroma fetches.
    to_buffer_420: wgpu::ComputePipeline,
    to_texture_420: wgpu::ComputePipeline,
    horizontal: wgpu::ComputePipeline,
    vertical: wgpu::ComputePipeline,
    /// Bound where a shader declares an f32 plane it doesn't read in this configuration.
    no_floats: wgpu::Buffer,
    #[cfg(target_os = "macos")]
    importer: Option<ketkino_hw::metal::MetalImporter>,
    /// Buffers waiting to be reused (allocating tens of MB per 4K frame is slow).
    pool: std::sync::Mutex<Vec<wgpu::Buffer>>,
    /// Render pipelines that pack planes into surfaces, by target format and entry point.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pack: std::sync::Mutex<std::collections::HashMap<(wgpu::TextureFormat, String), wgpu::RenderPipeline>>,
    /// Filter taps on the GPU, by (source size, output size, filter).
    taps: std::sync::Mutex<std::collections::HashMap<(u32, u32, u8), std::sync::Arc<GpuTaps>>>,
    pub adapter_name: String,
}

/// A conversion submitted to the GPU; [`GpuConverter::finish`] waits for it and returns the frame.
/// Keeping a few in flight overlaps the GPU work and the copy out with decoding the next frames.
pub struct PendingFrame {
    out: wgpu::Buffer,
    /// Staging copy, when the output buffer itself can't be mapped.
    readback: Option<wgpu::Buffer>,
    index: wgpu::SubmissionIndex,
    rx: std::sync::mpsc::Receiver<std::result::Result<(), wgpu::BufferAsyncError>>,
    meta: VideoFrame,
    stride: usize,
}

impl GpuConverter {
    /// A converter on its own device; `None` when there is no usable GPU.
    pub fn new() -> Option<Self> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(
            instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() }),
        )
        .ok()?;
        let adapter_name = adapter.get_info().name;
        // 16-bit textures for 10/12-bit planes; mappable storage buffers so results are read where
        // the GPU wrote them (unified memory: no staging copy).
        // Adapter-specific format features: Metal renders into R16/RG16 (10-bit output surfaces).
        let features = adapter.features()
            & (wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
                | wgpu::Features::MAPPABLE_PRIMARY_BUFFERS
                | wgpu::Features::TIMESTAMP_QUERY
                | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ketkino-gpu"),
            required_features: features,
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .ok()?;
        Some(Self::from_device(device, queue, adapter_name))
    }

    /// A converter on an existing device (the one an app already renders with, so output textures
    /// can be drawn directly). 10- and 12-bit sources need `TEXTURE_FORMAT_16BIT_NORM`.
    pub fn from_device(device: wgpu::Device, queue: wgpu::Queue, adapter_name: String) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("convert"),
            source: wgpu::ShaderSource::Wgsl(include_str!("convert.wgsl").into()),
        });
        let resample = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("resample"),
            source: wgpu::ShaderSource::Wgsl(include_str!("resample.wgsl").into()),
        });
        let pipeline = |module: &wgpu::ShaderModule, entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let (to_buffer, to_texture) = (pipeline(&module, "to_buffer"), pipeline(&module, "to_texture"));
        let (to_buffer_420, to_texture_420) = (pipeline(&module, "to_buffer_420"), pipeline(&module, "to_texture_420"));
        let (horizontal, vertical) = (pipeline(&resample, "horizontal"), pipeline(&resample, "vertical"));
        let no_floats =
            device.create_buffer(&wgpu::BufferDescriptor { label: Some("no floats"), size: 4, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        #[cfg(target_os = "macos")]
        let importer = ketkino_hw::metal::MetalImporter::new(&device).ok();
        GpuConverter {
            to_buffer,
            to_texture,
            to_buffer_420,
            to_texture_420,
            horizontal,
            vertical,
            no_floats,
            #[cfg(target_os = "macos")]
            importer,
            pool: std::sync::Mutex::new(Vec::new()),
            pack: std::sync::Mutex::new(std::collections::HashMap::new()),
            taps: std::sync::Mutex::new(std::collections::HashMap::new()),
            adapter_name,
            device,
            queue,
        }
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// The part of the frame converted: `(x, y, width, height)` in luma pixels.
    fn region(src: &VideoFrame, opts: &ConvertOptions) -> (u32, u32, u32, u32) {
        match opts.crop {
            Some((x, y, w, h)) => {
                let (x, y) = (x.min(src.width), y.min(src.height));
                (x, y, w.min(src.width - x), h.min(src.height - y))
            }
            None => (0, 0, src.width, src.height),
        }
    }

    fn params(&self, src: &VideoFrame, opts: &ConvertOptions, out_fmt: u32, out_stride: u32) -> Result<Params> {
        let fmt = src.format;
        if !(fmt.is_yuv() || matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16)) {
            return Err(Error::unsupported(format!("GPU conversion from {fmt:?}")));
        }
        let grey = !fmt.is_yuv();
        let (ssx, ssy) = fmt.chroma_shift();
        let (_, _, rw, rh) = Self::region(src, opts);
        let (w, h) = opts.size.unwrap_or((rw, rh));
        if w == 0 || h == 0 {
            return Err(Error::invalid("zero-sized output"));
        }
        // A crop goes through the resampling passes even at its own size.
        let scaled = (w, h) != (src.width, src.height) || opts.crop.is_some();
        // Scaled chroma is resampled to the output's chroma size (as on the CPU).
        let (cw, ch) = match (grey, scaled) {
            (true, _) => (0, 0),
            (false, false) => fmt.plane_size(1, src.width, src.height),
            (false, true) => (w.div_ceil(1 + ssx as u32), h.div_ceil(1 + ssy as u32)),
        };
        let k = yuv_coeffs(src, opts);
        Ok(Params {
            w,
            h,
            ssx: ssx as u32,
            ssy: ssy as u32,
            shift: if matches!(fmt, PixelFormat::P010 | PixelFormat::P210) { 6 } else { 0 },
            wide: (fmt.bytes_per_sample() == 2) as u32,
            biplanar: (fmt.plane_count() == 2) as u32,
            siting: (opts.siting == ChromaSiting::Centre) as u32,
            cw,
            ch,
            out_fmt,
            identity: k.identity as u32,
            out_stride,
            grey: grey as u32,
            float_src: scaled as u32,
            pad0: 0,
            y_off: k.y_off,
            y_scale: k.y_scale,
            c_off: k.c_off,
            c_scale: k.c_scale,
            rv: k.rv,
            gu: k.gu,
            gv: k.gv,
            bu: k.bu,
            peak: if out_fmt == 0 || out_fmt == 1 { 65535.0 } else { 255.0 },
            pad1: [0; 3],
        })
    }

    /// The frame's planes as textures: imported for hardware frames, uploaded for CPU ones.
    fn source(&self, src: &VideoFrame) -> Result<Source> {
        match &src.data {
            FrameData::Cpu(planes) => self.upload(src, planes),
            FrameData::Surface(_) => {
                #[cfg(target_os = "macos")]
                if let Some(imp) = &self.importer {
                    let pl = imp.import(&self.device, src)?;
                    let dummy = self.dummy();
                    return Ok(Source { y: pl.luma, u: pl.chroma, v: dummy });
                }
                // No zero-copy path: download and upload.
                let cpu = src.to_cpu()?;
                let FrameData::Cpu(planes) = &cpu.data else { unreachable!() };
                self.upload(&cpu, planes)
            }
        }
    }

    fn dummy(&self) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("unused plane"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    }

    fn upload(&self, src: &VideoFrame, planes: &Planes) -> Result<Source> {
        let fmt = src.format;
        let wide = fmt.bytes_per_sample() == 2;
        if wide && !self.device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
            return Err(Error::unsupported("16-bit textures aren't available on this GPU"));
        }
        let tex = |i: usize| -> wgpu::Texture {
            let (w, h) = fmt.plane_size(i, src.width, src.height);
            let format = match (fmt.channels_in_plane(i), wide) {
                (1, false) => wgpu::TextureFormat::R8Unorm,
                (1, true) => wgpu::TextureFormat::R16Unorm,
                (_, false) => wgpu::TextureFormat::Rg8Unorm,
                (_, true) => wgpu::TextureFormat::Rg16Unorm,
            };
            let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let t = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("plane"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.queue.write_texture(
                t.as_image_copy(),
                &planes.0[i].data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(planes.0[i].stride as u32), rows_per_image: None },
                size,
            );
            t
        };
        let y = tex(0);
        let (u, v) = match fmt.plane_count() {
            1 => (self.dummy(), self.dummy()),
            2 => (tex(1), self.dummy()),
            _ => (tex(1), tex(2)),
        };
        Ok(Source { y, u, v })
    }

    fn bind(&self, pipeline: &wgpu::ComputePipeline, params: &Params, s: &Source, floats: Option<&FloatPlanes>, out: wgpu::BindingResource) -> wgpu::BindGroup {
        let uniform = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("params"),
            contents: bytemuck::bytes_of(params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let (yv, uv, vv) = (view(&s.y), view(&s.u), view(&s.v));
        let out_binding = if matches!(out, wgpu::BindingResource::Buffer(_)) { 4 } else { 5 };
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&yv) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&uv) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&vv) },
                wgpu::BindGroupEntry { binding: out_binding, resource: out },
                wgpu::BindGroupEntry { binding: 6, resource: floats.map_or(&self.no_floats, |f| &f.y).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: floats.map_or(&self.no_floats, |f| &f.u).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: floats.map_or(&self.no_floats, |f| &f.v).as_entire_binding() },
            ],
        })
    }

    /// Records the resampling passes that bring `src`'s planes to the output size given by
    /// `params` (which `params()` set up for scaling).
    fn record_resample(
        &self,
        enc: &mut wgpu::CommandEncoder,
        prof: &mut Option<Profiler>,
        src: &VideoFrame,
        s: &Source,
        params: &Params,
        opts: &ConvertOptions,
    ) -> FloatPlanes {
        let filter = opts.filter;
        let (rx, ry, rw, rh) = Self::region(src, opts);
        let (ssx, ssy) = src.format.chroma_shift();
        // Chroma samples covering the region, and where they start in the chroma plane.
        let (cx0, cy0) = (rx >> ssx, ry >> ssy);
        let (ccw, cch) = ((rx + rw).div_ceil(1 << ssx) - cx0, (ry + rh).div_ceil(1 << ssy) - cy0);
        let d = &self.device;
        let floats = |_label: &str, n: u32| self.pooled(n as u64 * 4, wgpu::BufferUsages::STORAGE);
        let mut used = Vec::new();
        let fmt = src.format;
        // Normalised texel to code value (exact up to float rounding: no round or shift needed).
        let scale = if params.wide == 1 { 65535.0 / (1u32 << params.shift) as f32 } else { 255.0 };
        // One plane group: luma (mode 0) or both chroma channels (mode 1 biplanar, 2 planar).
        let mut plane = |mode: u32, (sw, sh): (u32, u32), (x0, y0): (u32, u32), (dw, dh): (u32, u32), outs: [&wgpu::Buffer; 2]| {
            let hx = self.gpu_taps(sw, dw, filter);
            let hy = self.gpu_taps(sh, dh, filter);
            let mid_w = dw.next_multiple_of(4);
            let rp = |n: usize| ResampleParams { src_w: sw, src_h: sh, dst_w: dw, dst_h: dh, n: n as u32, mode, mid_w, x0, scale, y0, pad1: [0; 2] };
            let uniform = |p: ResampleParams| {
                d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("resample"),
                    contents: bytemuck::bytes_of(&p),
                    usage: wgpu::BufferUsages::UNIFORM,
                })
            };
            let (hu, vu) = (uniform(rp(hx.n)), uniform(rp(hy.n)));
            let mids = [floats("mid", mid_w * sh), floats("mid", if mode == 0 { 4 } else { mid_w * sh })];
            let (yv, uv, vv) = (s.y.create_view(&Default::default()), s.u.create_view(&Default::default()), s.v.create_view(&Default::default()));
            let hb = d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("horizontal"),
                layout: &self.horizontal.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: hu.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&yv) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&uv) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&vv) },
                    wgpu::BindGroupEntry { binding: 4, resource: hx.first.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: hx.weights_t.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: mids[0].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: mids[1].as_entire_binding() },
                ],
            });
            {
                let tw = prof.as_mut().and_then(|p| p.writes(&format!("h{mode}")));
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: tw });
                pass.set_pipeline(&self.horizontal);
                pass.set_bind_group(0, &hb, &[]);
                pass.dispatch_workgroups(dw.div_ceil(64), sh.div_ceil(4), 1);
            }
            for c in 0..if mode == 0 { 1 } else { 2 } {
                let vb = d.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("vertical"),
                    layout: &self.vertical.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: vu.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 4, resource: hy.first.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 5, resource: hy.weights.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 6, resource: outs[c].as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 8, resource: mids[c].as_entire_binding() },
                    ],
                });
                let tw = prof.as_mut().and_then(|p| p.writes(&format!("v{mode}.{c}")));
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: tw });
                pass.set_pipeline(&self.vertical);
                pass.set_bind_group(0, &vb, &[]);
                pass.dispatch_workgroups(dw.div_ceil(4).div_ceil(16), dh.div_ceil(16), 1);
            }
            used.extend(mids);
        };
        let fy = floats("fy", params.w * params.h);
        plane(0, (rw, rh), (rx, ry), (params.w, params.h), [&fy, &self.no_floats]);
        let (fu, fv) = if params.grey == 1 {
            (floats("fu", 1), floats("fv", 1))
        } else {
            let (fu, fv) = (floats("fu", params.cw * params.ch), floats("fv", params.cw * params.ch));
            let mode = if fmt.plane_count() == 2 { 1 } else { 2 };
            plane(mode, (ccw, cch), (cx0, cy0), (params.cw, params.ch), [&fu, &fv]);
            (fu, fv)
        };
        self.recycle(used);
        FloatPlanes { y: fy, u: fu, v: fv }
    }

    /// Converts `src` as `ketkino_scale::convert` would, returning a CPU frame. Supports YUV and
    /// grey sources (CPU or hardware frames), scaling, and `Rgb48`, `Rgba64` or `Rgba8` output.
    pub fn convert(&self, src: &VideoFrame, opts: &ConvertOptions) -> Result<VideoFrame> {
        let p = self.submit(src, opts)?;
        self.finish(p)
    }

    fn take_buffer(&self, size: u64, mappable: bool) -> wgpu::Buffer {
        let usage =
            if mappable { wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::MAP_READ } else { wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC };
        self.pooled(size, usage)
    }

    /// A buffer of exactly `size` bytes and `usage`, from the pool when one is free. Hand it back
    /// with [`recycle`](Self::recycle) once the work using it has been submitted (wgpu keeps it
    /// alive until that work finishes, and later work is ordered after it).
    fn pooled(&self, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let size = size.max(4);
        let mut pool = self.pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(i) = pool.iter().position(|b| b.size() == size && b.usage() == usage) {
            return pool.swap_remove(i);
        }
        drop(pool);
        self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("pooled"), size, usage, mapped_at_creation: false })
    }

    fn recycle(&self, buffers: impl IntoIterator<Item = wgpu::Buffer>) {
        let mut pool = self.pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        pool.extend(buffers);
        // Bound the pool: a change of resolution shouldn't keep old buffers forever.
        let excess = pool.len().saturating_sub(32);
        pool.drain(..excess);
    }

    fn gpu_taps(&self, src: u32, dst: u32, filter: ketkino_scale::Filter) -> std::sync::Arc<GpuTaps> {
        let key = (src, dst, filter as u8);
        let mut cache = self.taps.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(t) = cache.get(&key) {
            return t.clone();
        }
        let t = ketkino_scale::taps(src as usize, dst as usize, filter);
        let init = |label, bytes: &[u8]| {
            self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents: bytes, usage: wgpu::BufferUsages::STORAGE })
        };
        let dst = dst as usize;
        let transposed: Vec<f32> = (0..t.n).flat_map(|k| (0..dst).map(move |x| (k, x))).map(|(k, x)| t.weights[x * t.n + k]).collect();
        let g = std::sync::Arc::new(GpuTaps {
            n: t.n,
            weights_t: init("weights t", bytemuck::cast_slice(&transposed)),
            first: init("first", bytemuck::cast_slice(&t.first)),
            weights: init("weights", bytemuck::cast_slice(&t.weights)),
        });
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(key, g.clone());
        g
    }

    /// Starts a conversion to a CPU frame without waiting for it.
    pub fn submit(&self, src: &VideoFrame, opts: &ConvertOptions) -> Result<PendingFrame> {
        let out_fmt = match opts.format {
            PixelFormat::Rgb48 => 0,
            PixelFormat::Rgba64 => 1,
            PixelFormat::Rgba8 => 2,
            other => return Err(Error::unsupported(format!("GPU conversion to {other:?}"))),
        };
        let (_, _, rw, rh) = Self::region(src, opts);
        let (w, h) = opts.size.unwrap_or((rw, rh));
        // Rows are padded to whole words so neighbouring rows never share one.
        let out_stride = (w as usize * [6usize, 8, 4][out_fmt as usize]).next_multiple_of(4);
        let params = self.params(src, opts, out_fmt, out_stride as u32)?;
        let source = self.source(src)?;
        let mut enc = self.device.create_command_encoder(&Default::default());
        let mut prof = Profiler::new(&self.device);
        let floats = (params.float_src == 1).then(|| self.record_resample(&mut enc, &mut prof, src, &source, &params, opts));
        let out_size = (out_stride * h as usize).max(4) as u64;
        let mappable = self.device.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS);
        let out = self.take_buffer(out_size, mappable);
        let readback = (!mappable).then(|| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: out_size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let is420 = params.ssx == 1 && params.ssy == 1 && params.grey == 0;
        let pipe = if is420 { &self.to_buffer_420 } else { &self.to_buffer };
        let bind = self.bind(pipe, &params, &source, floats.as_ref(), out.as_entire_binding());
        {
            let tw = prof.as_mut().and_then(|p| p.writes("convert"));
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: tw });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(w.div_ceil(2).div_ceil(16), if is420 { h.div_ceil(2) } else { h }.div_ceil(16), 1);
        }
        if let Some(rb) = &readback {
            enc.copy_buffer_to_buffer(&out, 0, rb, 0, out_size);
        }
        let timing = prof.as_ref().map(|p| p.resolve(&self.device, &mut enc));
        let index = self.queue.submit([enc.finish()]);
        if let (Some(p), Some(read)) = (&prof, &timing) {
            p.print(&self.device, &self.queue, read);
        }
        if let Some(f) = floats {
            self.recycle([f.y, f.u, f.v]);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        readback.as_ref().unwrap_or(&out).slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let meta = VideoFrame {
            width: w,
            height: h,
            format: opts.format,
            colour: ColourInfo { matrix: ColourMatrix::Identity, range: ColourRange::Full, ..src.colour },
            pts: src.pts,
            duration: src.duration,
            sar: src.sar,
            interlaced: src.interlaced,
            top_field_first: src.top_field_first,
            data: FrameData::Cpu(Planes(Vec::new())),
        };
        Ok(PendingFrame { out, readback, index, rx, meta, stride: out_stride })
    }

    /// Waits for a submitted conversion and copies the result out.
    pub fn finish(&self, p: PendingFrame) -> Result<VideoFrame> {
        self.device
            .poll(wgpu::PollType::Wait { submission_index: Some(p.index), timeout: None })
            .map_err(|e| Error::invalid(format!("GPU poll failed: {e}")))?;
        p.rx.recv().map_err(|e| Error::invalid(e.to_string()))?.map_err(|e| Error::invalid(format!("GPU readback failed: {e}")))?;
        let mapped_buf = p.readback.as_ref().unwrap_or(&p.out);
        let len = p.stride * p.meta.height as usize;
        let data = {
            let mapped = mapped_buf.slice(..).get_mapped_range().map_err(|e| Error::invalid(format!("GPU readback failed: {e}")))?;
            // One plain copy: splitting it across cores was measured slower (it is bandwidth-bound).
            mapped[..len].to_vec()
        };
        mapped_buf.unmap();
        self.pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(p.out);
        let mut f = p.meta;
        f.data = FrameData::Cpu(Planes(vec![Plane { data, stride: p.stride }]));
        Ok(f)
    }

    /// Converts `src` to an `Rgba8Unorm` texture that stays on the GPU (for display). The work is
    /// submitted but not waited for; wgpu orders it before any later use of the texture.
    pub fn convert_to_texture(&self, src: &VideoFrame, opts: &ConvertOptions) -> Result<wgpu::Texture> {
        let opts = ConvertOptions { format: PixelFormat::Rgba8, ..opts.clone() };
        let params = self.params(src, &opts, 2, 0)?;
        let source = self.source(src)?;
        let mut enc = self.device.create_command_encoder(&Default::default());
        let mut prof = Profiler::new(&self.device);
        let floats = (params.float_src == 1).then(|| self.record_resample(&mut enc, &mut prof, src, &source, &params, &opts));
        let out = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rgba"),
            size: wgpu::Extent3d { width: params.w, height: params.h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = out.create_view(&Default::default());
        let is420 = params.ssx == 1 && params.ssy == 1 && params.grey == 0;
        let pipe = if is420 { &self.to_texture_420 } else { &self.to_texture };
        let bind = self.bind(pipe, &params, &source, floats.as_ref(), wgpu::BindingResource::TextureView(&view));
        {
            let tw = prof.as_mut().and_then(|p| p.writes("convert"));
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: tw });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(params.w.div_ceil(2).div_ceil(16), if is420 { params.h.div_ceil(2) } else { params.h }.div_ceil(16), 1);
        }
        let timing = prof.as_ref().map(|p| p.resolve(&self.device, &mut enc));
        self.queue.submit([enc.finish()]);
        if let (Some(p), Some(read)) = (&prof, &timing) {
            p.print(&self.device, &self.queue, read);
        }
        if let Some(f) = floats {
            self.recycle([f.y, f.u, f.v]);
        }
        Ok(out)
    }

    /// Blocks until the GPU has finished all submitted work.
    pub fn wait(&self) -> Result<()> {
        self.device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
            .map(|_| ())
            .map_err(|e| Error::invalid(format!("GPU poll failed: {e}")))
    }
}
