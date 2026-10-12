//! Scaling straight into encoder surfaces: a decoded VideoToolbox picture is read without a copy,
//! resampled with the same taps as `ketkino-scale`, and drawn into the planes of a
//! [`SurfacePool`] pixel buffer that a VideoToolbox encoder takes as it is. No pixel touches the
//! CPU between the decoder and the encoder.

use crate::{GpuConverter, Params};
use bytemuck::{Pod, Zeroable};
use ketkino_core::{ColourRange, Error, FrameData, PixelFormat, Result, VideoFrame};
use ketkino_hw::SurfacePool;
use ketkino_scale::{ConvertOptions, Filter};
use wgpu::util::DeviceExt;

/// Where the picture goes: the part of the source to use (`None`: all of it), the size it is
/// scaled to, and its top-left corner in the output (the rest is black). Sizes and corner even.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub crop: Option<(u32, u32, u32, u32)>,
    pub size: (u32, u32),
    pub at: (u32, u32),
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PackParams {
    img_x: u32,
    img_y: u32,
    img_w: u32,
    img_h: u32,
    factor: f32,
    out_max: f32,
    norm: f32,
    black: f32,
}

/// A picture being drawn on the GPU; [`GpuConverter::finish_draw`] waits for it. Keeping one in
/// flight overlaps the GPU work with encoding the previous picture.
pub struct PendingDraw {
    index: wgpu::SubmissionIndex,
    frame: VideoFrame,
}

impl PendingDraw {
    /// The picture (its pixels are complete only after [`GpuConverter::finish_draw`]).
    pub fn frame(&self) -> &VideoFrame {
        &self.frame
    }

    pub fn set_sar(&mut self, sar: ketkino_core::Rational) {
        self.frame.sar = sar;
    }
}

impl GpuConverter {
    /// Draws `src` (a VideoToolbox surface, imported without a copy) into a new surface from
    /// `pool`, scaled and placed as `place` says, keeping its range and matrix. Returns once the
    /// GPU has finished, so the surface can go to an encoder.
    pub fn draw_to_surface(&self, src: &VideoFrame, place: &Placement, filter: Filter, pool: &SurfacePool) -> Result<VideoFrame> {
        let p = self.submit_draw(src, place, filter, pool)?;
        self.finish_draw(p)
    }

    /// Waits for a drawn picture; its surface can then go to an encoder.
    pub fn finish_draw(&self, p: PendingDraw) -> Result<VideoFrame> {
        self.device
            .poll(wgpu::PollType::Wait { submission_index: Some(p.index), timeout: None })
            .map_err(|e| Error::invalid(format!("GPU poll failed: {e}")))?;
        Ok(p.frame)
    }

    /// [`draw_to_surface`](Self::draw_to_surface) without waiting for the GPU.
    pub fn submit_draw(&self, src: &VideoFrame, place: &Placement, filter: Filter, pool: &SurfacePool) -> Result<PendingDraw> {
        let importer = self.importer.as_ref().ok_or_else(|| Error::unsupported("no Metal texture cache"))?;
        if !matches!(src.data, FrameData::Surface(_)) || !src.format.is_yuv() {
            return Err(Error::invalid("draw_to_surface takes a YUV hardware frame"));
        }
        let out = pool.surface()?;
        let out_fmt = out.format();
        let (ow, oh) = out.size();
        let (iw, ih) = place.size;
        if iw == 0 || ih == 0 || place.at.0 + iw > ow || place.at.1 + ih > oh {
            return Err(Error::invalid(format!("a {iw}x{ih} picture at {:?} in a {ow}x{oh} surface", place.at)));
        }
        let (osx, osy) = out_fmt.chroma_shift();
        let (icw, ich) = (iw.div_ceil(1 << osx), ih.div_ceil(1 << osy));
        let wide = src.format.bytes_per_sample() == 2;
        let params = Params {
            w: iw,
            h: ih,
            cw: icw,
            ch: ich,
            wide: wide as u32,
            shift: if matches!(src.format, PixelFormat::P010 | PixelFormat::P210) { 6 } else { 0 },
            ..Zeroable::zeroed()
        };
        let opts = ConvertOptions { crop: place.crop, size: Some(place.size), filter, ..Default::default() };
        let s = self.source(src)?;
        let mut enc = self.device.create_command_encoder(&Default::default());
        let floats = self.record_resample(&mut enc, &mut None, src, &s, &params, &opts);

        let targets = importer.import_target(&self.device, &out)?;
        let (sd, od) = (src.format.bit_depth() as i32, out_fmt.bit_depth() as i32);
        let out_wide = out_fmt.bytes_per_sample() == 2;
        let full = src.colour.range == ColourRange::Full;
        let unit = (1u32 << (od - 8)) as f32;
        let pack = |chroma: bool, rect: (u32, u32, u32, u32)| PackParams {
            img_x: rect.0,
            img_y: rect.1,
            img_w: rect.2,
            img_h: rect.3,
            factor: 2f32.powi(od - sd),
            out_max: ((1u32 << od) - 1) as f32,
            norm: if out_wide { (1u32 << (16 - od)) as f32 / 65535.0 } else { 1.0 / 255.0 },
            black: match (chroma, full) {
                (true, _) => 128.0 * unit,
                (false, true) => 0.0,
                (false, false) => 16.0 * unit,
            },
        };
        let luma = pack(false, (place.at.0, place.at.1, iw, ih));
        let chroma = pack(true, (place.at.0 >> osx, place.at.1 >> osy, icw, ich));
        self.draw_plane(&mut enc, &targets.luma, "luma", &luma, &floats.y, &self.no_floats);
        self.draw_plane(&mut enc, &targets.chroma, "chroma", &chroma, &floats.u, &floats.v);
        let index = self.queue.submit([enc.finish()]);
        // wgpu keeps what the submitted work uses alive; the buffers are reused only by later
        // submissions, which the queue orders after this one.
        drop(targets);
        self.recycle([floats.y, floats.u, floats.v]);
        let frame = VideoFrame {
            width: ow,
            height: oh,
            format: out_fmt,
            colour: src.colour,
            pts: src.pts,
            duration: src.duration,
            sar: src.sar,
            interlaced: src.interlaced,
            top_field_first: src.top_field_first,
            data: FrameData::Surface(std::sync::Arc::new(out)),
        };
        Ok(PendingDraw { index, frame })
    }

    fn draw_plane(&self, enc: &mut wgpu::CommandEncoder, target: &wgpu::Texture, entry: &str, p: &PackParams, a: &wgpu::Buffer, b: &wgpu::Buffer) {
        let pipeline = self.pack_pipeline(target.format(), entry);
        let uniform = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pack"),
            contents: bytemuck::bytes_of(p),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pack"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: a.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: b.as_entire_binding() },
            ],
        });
        let view = target.create_view(&Default::default());
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(entry),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }

    /// The packing pipeline for one target format (luma or chroma entry point), built once.
    fn pack_pipeline(&self, format: wgpu::TextureFormat, entry: &str) -> wgpu::RenderPipeline {
        let mut cache = self.pack.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cache
            .entry((format, entry.to_string()))
            .or_insert_with(|| {
                let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("pack"),
                    source: wgpu::ShaderSource::Wgsl(include_str!("pack.wgsl").into()),
                });
                self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(entry),
                    layout: None,
                    vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    fragment: Some(wgpu::FragmentState {
                        module: &module,
                        entry_point: Some(entry),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    multiview_mask: None,
                    cache: None,
                })
            })
            .clone()
    }
}
