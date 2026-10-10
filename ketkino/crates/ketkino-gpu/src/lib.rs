//! GPU conversion and scaling with wgpu compute.
//!
//! The CPU code in `ketkino-scale` is the reference: results must agree within one 16-bit code
//! value (ketkino.md §9 K2). Today: YUV to RGB, no scaling yet.

use bytemuck::{Pod, Zeroable};
use ketkino_core::{ColourInfo, ColourMatrix, ColourRange, Error, FrameData, PixelFormat, Plane, Planes, Result, VideoFrame};
use ketkino_scale::{ChromaSiting, ConvertOptions, yuv_coeffs};
use wgpu::util::DeviceExt;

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
    y_stride: u32,
    c_stride: u32,
    cw: u32,
    ch: u32,
    out_fmt: u32,
    identity: u32,
    out_stride: u32,
    grey: u32,
    y_off: f32,
    y_scale: f32,
    c_off: f32,
    c_scale: f32,
    rv: f32,
    gu: f32,
    gv: f32,
    bu: f32,
    peak: f32,
    pad: [u32; 3],
}

/// A GPU context with the conversion pipeline compiled. Create once and reuse.
pub struct GpuConverter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    pub adapter_name: String,
}

impl GpuConverter {
    /// `None` when there is no usable GPU adapter (callers fall back to the CPU).
    pub fn new() -> Option<Self> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(
            instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() }),
        )
        .ok()?;
        let adapter_name = adapter.get_info().name;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ketkino-gpu"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .ok()?;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("convert"),
            source: wgpu::ShaderSource::Wgsl(include_str!("convert.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("convert"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        Some(GpuConverter { device, queue, pipeline, adapter_name })
    }

    /// Converts `src` as `ketkino_scale::convert` would. Supports YUV and grey sources, no
    /// scaling, and `Rgb48`, `Rgba64` or `Rgba8` output.
    pub fn convert(&self, src: &VideoFrame, opts: &ConvertOptions) -> Result<VideoFrame> {
        let FrameData::Cpu(planes) = &src.data else {
            return Err(Error::invalid("convert needs a CPU frame"));
        };
        let fmt = src.format;
        if !(fmt.is_yuv() || matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16)) {
            return Err(Error::unsupported(format!("GPU conversion from {fmt:?}")));
        }
        if opts.size.is_some_and(|s| s != (src.width, src.height)) {
            return Err(Error::unsupported("GPU scaling isn't implemented yet"));
        }
        let out_fmt = match opts.format {
            PixelFormat::Rgb48 => 0,
            PixelFormat::Rgba64 => 1,
            PixelFormat::Rgba8 => 2,
            other => return Err(Error::unsupported(format!("GPU conversion to {other:?}"))),
        };
        let (w, h) = (src.width, src.height);
        let grey = !fmt.is_yuv();
        let biplanar = fmt.plane_count() == 2;
        let (ssx, ssy) = fmt.chroma_shift();
        let (cw, ch) = if grey { (0, 0) } else { fmt.plane_size(1, w, h) };
        let k = yuv_coeffs(src, opts);
        let wide = fmt.bytes_per_sample() == 2;
        let peak = if out_fmt == 2 { 255.0 } else { 65535.0 };
        let out_bytes_per_px = [6usize, 8, 4][out_fmt as usize];
        // Rows are padded to whole words so neighbouring rows never share one.
        let out_stride = (w as usize * out_bytes_per_px).next_multiple_of(4);
        let params = Params {
            w,
            h,
            ssx: ssx as u32,
            ssy: ssy as u32,
            shift: if matches!(fmt, PixelFormat::P010 | PixelFormat::P210) { 6 } else { 0 },
            wide: wide as u32,
            biplanar: biplanar as u32,
            siting: (opts.siting == ChromaSiting::Centre) as u32,
            y_stride: planes.0[0].stride as u32,
            c_stride: planes.0.get(1).map_or(0, |p| p.stride) as u32,
            cw,
            ch,
            out_fmt,
            identity: k.identity as u32,
            out_stride: out_stride as u32,
            grey: grey as u32,
            y_off: k.y_off,
            y_scale: k.y_scale,
            c_off: k.c_off,
            c_scale: k.c_scale,
            rv: k.rv,
            gu: k.gu,
            gv: k.gv,
            bu: k.bu,
            peak,
            pad: [0; 3],
        };
        if !grey && !biplanar && planes.0[1].stride != planes.0[2].stride {
            return Err(Error::unsupported("U and V planes with different strides"));
        }

        let timing = std::env::var_os("KETKINO_GPU_TIMING").is_some();
        let t0 = std::time::Instant::now();
        let d = &self.device;
        let storage = |label: &str, bytes: &[u8]| {
            // Storage bindings need a whole number of words, and at least one.
            let mut padded = bytes.to_vec();
            padded.resize(padded.len().next_multiple_of(4).max(4), 0);
            d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents: &padded, usage: wgpu::BufferUsages::STORAGE })
        };
        let none: [u8; 4] = [0; 4];
        let yb = storage("y", &planes.0[0].data);
        let ub = storage("u", planes.0.get(1).map_or(&none[..], |p| &p.data));
        let vb = storage("v", if biplanar { &none[..] } else { planes.0.get(2).map_or(&none[..], |p| &p.data) });
        let uniform = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let out_size = (out_stride * h as usize) as u64;
        let outb = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("out"),
            size: out_size.max(4),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: out_size.max(4),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("convert"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[entry(0, &uniform), entry(1, &yb), entry(2, &ub), entry(3, &vb), entry(4, &outb)],
        });
        let t_upload = t0.elapsed();
        let mut enc = d.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(w.div_ceil(2).div_ceil(16), h.div_ceil(16), 1);
        }
        if timing {
            // Run the compute alone first so it can be timed apart from the readback.
            self.queue.submit([enc.finish()]);
            d.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).map_err(|e| Error::invalid(format!("GPU poll failed: {e}")))?;
            enc = d.create_command_encoder(&Default::default());
        }
        let t_compute = t0.elapsed();
        enc.copy_buffer_to_buffer(&outb, 0, &readback, 0, out_size.max(4));
        self.queue.submit([enc.finish()]);

        let (tx, rx) = std::sync::mpsc::channel();
        readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        d.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).map_err(|e| Error::invalid(format!("GPU poll failed: {e}")))?;
        rx.recv().map_err(|e| Error::invalid(e.to_string()))?.map_err(|e| Error::invalid(format!("GPU readback failed: {e}")))?;
        let data = readback.slice(..).get_mapped_range().map_err(|e| Error::invalid(format!("GPU readback failed: {e}")))?[..out_size as usize].to_vec();
        readback.unmap();
        if timing {
            let t = t0.elapsed();
            eprintln!(
                "gpu convert {w}x{h}: upload {:.2} ms, compute {:.2} ms, readback {:.2} ms, total {:.2} ms",
                t_upload.as_secs_f64() * 1e3,
                (t_compute - t_upload).as_secs_f64() * 1e3,
                (t - t_compute).as_secs_f64() * 1e3,
                t.as_secs_f64() * 1e3
            );
        }

        Ok(VideoFrame {
            width: w,
            height: h,
            format: opts.format,
            colour: ColourInfo { matrix: ColourMatrix::Identity, range: ColourRange::Full, ..src.colour },
            pts: src.pts,
            duration: src.duration,
            sar: src.sar,
            interlaced: src.interlaced,
            top_field_first: src.top_field_first,
            data: FrameData::Cpu(Planes(vec![Plane { data, stride: out_stride }])),
        })
    }
}

fn entry(binding: u32, b: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource: b.as_entire_binding() }
}
