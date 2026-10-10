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
    pad0: [u32; 2],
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
    #[cfg(target_os = "macos")]
    importer: Option<ketkino_hw::metal::MetalImporter>,
    /// Output buffers waiting to be reused (allocating 50 MB per 4K frame is slow).
    pool: std::sync::Mutex<Vec<wgpu::Buffer>>,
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
        let features = adapter.features() & (wgpu::Features::TEXTURE_FORMAT_16BIT_NORM | wgpu::Features::MAPPABLE_PRIMARY_BUFFERS);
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
        let pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let (to_buffer, to_texture) = (pipeline("to_buffer"), pipeline("to_texture"));
        #[cfg(target_os = "macos")]
        let importer = ketkino_hw::metal::MetalImporter::new(&device).ok();
        GpuConverter {
            to_buffer,
            to_texture,
            #[cfg(target_os = "macos")]
            importer,
            pool: std::sync::Mutex::new(Vec::new()),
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

    fn params(&self, src: &VideoFrame, opts: &ConvertOptions, out_fmt: u32, out_stride: u32) -> Result<Params> {
        let fmt = src.format;
        if !(fmt.is_yuv() || matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16)) {
            return Err(Error::unsupported(format!("GPU conversion from {fmt:?}")));
        }
        if opts.size.is_some_and(|s| s != (src.width, src.height)) {
            return Err(Error::unsupported("GPU scaling isn't implemented yet"));
        }
        let grey = !fmt.is_yuv();
        let (ssx, ssy) = fmt.chroma_shift();
        let (cw, ch) = if grey { (0, 0) } else { fmt.plane_size(1, src.width, src.height) };
        let k = yuv_coeffs(src, opts);
        Ok(Params {
            w: src.width,
            h: src.height,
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
            pad0: [0; 2],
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

    fn bind(&self, pipeline: &wgpu::ComputePipeline, params: &Params, s: &Source, out: wgpu::BindingResource) -> wgpu::BindGroup {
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
            ],
        })
    }

    /// Converts `src` as `ketkino_scale::convert` would, returning a CPU frame. Supports YUV and
    /// grey sources (CPU or hardware frames), no scaling, and `Rgb48`, `Rgba64` or `Rgba8` output.
    pub fn convert(&self, src: &VideoFrame, opts: &ConvertOptions) -> Result<VideoFrame> {
        let p = self.submit(src, opts)?;
        self.finish(p)
    }

    fn take_buffer(&self, size: u64, mappable: bool) -> wgpu::Buffer {
        let mut pool = self.pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(i) = pool.iter().position(|b| b.size() == size) {
            return pool.swap_remove(i);
        }
        let usage =
            if mappable { wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::MAP_READ } else { wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC };
        self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("out"), size, usage, mapped_at_creation: false })
    }

    /// Starts a conversion to a CPU frame without waiting for it.
    pub fn submit(&self, src: &VideoFrame, opts: &ConvertOptions) -> Result<PendingFrame> {
        let out_fmt = match opts.format {
            PixelFormat::Rgb48 => 0,
            PixelFormat::Rgba64 => 1,
            PixelFormat::Rgba8 => 2,
            other => return Err(Error::unsupported(format!("GPU conversion to {other:?}"))),
        };
        let (w, h) = (src.width, src.height);
        // Rows are padded to whole words so neighbouring rows never share one.
        let out_stride = (w as usize * [6usize, 8, 4][out_fmt as usize]).next_multiple_of(4);
        let params = self.params(src, opts, out_fmt, out_stride as u32)?;
        let source = self.source(src)?;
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
        let bind = self.bind(&self.to_buffer, &params, &source, out.as_entire_binding());
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.to_buffer);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(w.div_ceil(2).div_ceil(16), h.div_ceil(16), 1);
        }
        if let Some(rb) = &readback {
            enc.copy_buffer_to_buffer(&out, 0, rb, 0, out_size);
        }
        let index = self.queue.submit([enc.finish()]);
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
        let out = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rgba"),
            size: wgpu::Extent3d { width: src.width, height: src.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = out.create_view(&Default::default());
        let bind = self.bind(&self.to_texture, &params, &source, wgpu::BindingResource::TextureView(&view));
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.to_texture);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(src.width.div_ceil(2).div_ceil(16), src.height.div_ceil(16), 1);
        }
        self.queue.submit([enc.finish()]);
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
