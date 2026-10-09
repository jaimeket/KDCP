//! DCP → screener file (plan Phase 7 "Export"): decodes a composition with the Player's
//! pipeline and encodes it with FFmpeg.
//!
//! The bundled FFmpeg is LGPL-only, so there is no libx264: MP4 uses Apple's hardware
//! H.264 encoder (`h264_videotoolbox`) with AAC, ProRes uses `prores_ks` with PCM audio.

use std::path::Path;
use std::sync::Once;

use ff::format::{Pixel, Sample, sample::Type as SampleType};
use ff::{ChannelLayout, Rational, codec, encoder, frame};
use ffmpeg_next as ff;
use kdcp_j2k::{J2kDecoder, OpenJpeg};
use kdcp_playback::{Composition, Display, DisplayConverter, downmix};
use rayon::prelude::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Playback(#[from] kdcp_playback::Error),
    #[error("ffmpeg: {0}")]
    Ffmpeg(#[from] ff::Error),
    #[error("{0}")]
    Other(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// H.264 (hardware) + AAC in an MP4.
    Mp4,
    /// ProRes 422 HQ + 24-bit PCM in a QuickTime MOV.
    ProRes,
}

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub format: Format,
    /// Decode at half resolution (JPEG2000 `reduce`), e.g. 2K → 999×540.
    pub half_size: bool,
    pub burn_subtitles: bool,
    /// Video bitrate for MP4, in Mbit/s.
    pub mbps: u32,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            format: Format::Mp4,
            half_size: false,
            burn_subtitles: true,
            mbps: 12,
        }
    }
}

static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        let _ = ff::init();
        ff::util::log::set_level(ff::util::log::Level::Error);
    });
}

/// BT.709 limited-range Y'CbCr from 8-bit RGB. Returns (y, cb, cr) scaled to `bits`.
fn yuv(r: u8, g: u8, b: u8, bits: u32) -> (u16, u16, u16) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) / 1.8556;
    let cr = (r - y) / 1.5748;
    let s = (1u32 << (bits - 8)) as f32;
    (
        ((16.0 + 219.0 * y) * s + 0.5) as u16,
        ((128.0 + 224.0 * cb) * s + 0.5) as u16,
        ((128.0 + 224.0 * cr) * s + 0.5) as u16,
    )
}

/// Fills `out` (YUV420P or YUV422P10LE) from RGBA. Width and height must be even.
fn fill_frame(out: &mut frame::Video, rgba: &[u8], w: usize, h: usize, format: Format) {
    let (bits, sub_v) = match format {
        Format::Mp4 => (8, 2),
        Format::ProRes => (10, 1),
    };
    let wide = bits > 8;
    // Full-resolution luma and half-width chroma (averaged over 2 × sub_v pixels).
    let mut luma = vec![0u16; w * h];
    let mut cb = vec![0u16; (w / 2) * (h / sub_v)];
    let mut cr = vec![0u16; (w / 2) * (h / sub_v)];
    luma.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, l) in row.iter_mut().enumerate() {
            let p = (y * w + x) * 4;
            *l = yuv(rgba[p], rgba[p + 1], rgba[p + 2], bits).0;
        }
    });
    cb.par_chunks_mut(w / 2)
        .zip(cr.par_chunks_mut(w / 2))
        .enumerate()
        .for_each(|(cy, (cbr, crr))| {
            for cx in 0..w / 2 {
                let (mut sb, mut sr, mut n) = (0u32, 0u32, 0u32);
                for dy in 0..sub_v {
                    for dx in 0..2 {
                        let p = ((cy * sub_v + dy) * w + cx * 2 + dx) * 4;
                        let (_, b, r) = yuv(rgba[p], rgba[p + 1], rgba[p + 2], bits);
                        sb += b as u32;
                        sr += r as u32;
                        n += 1;
                    }
                }
                cbr[cx] = ((sb + n / 2) / n) as u16;
                crr[cx] = ((sr + n / 2) / n) as u16;
            }
        });
    for (plane, data, pw) in [(0, &luma, w), (1, &cb, w / 2), (2, &cr, w / 2)] {
        let stride = out.stride(plane);
        let dst = out.data_mut(plane);
        for (row, src) in data.chunks(pw).enumerate() {
            if wide {
                for (x, v) in src.iter().enumerate() {
                    dst[row * stride + x * 2..][..2].copy_from_slice(&v.to_le_bytes());
                }
            } else {
                for (x, v) in src.iter().enumerate() {
                    dst[row * stride + x] = *v as u8;
                }
            }
        }
    }
}

/// Exports `comp` to `path`. `progress(done, total)` counts frames; `cancel()` is polled
/// between batches.
pub fn export(
    comp: &Composition,
    path: &Path,
    opts: &ExportOptions,
    progress: &(dyn Fn(u64, u64) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    init();
    let reduce = u8::from(opts.half_size);
    let (w, h) = (
        (comp.width >> reduce) as usize & !1,
        (comp.height >> reduce) as usize & !1,
    );
    let fps = comp.fps as i32;
    let total = comp.frames;
    let has_sound = comp.has_sound();

    let mut octx = ff::format::output(&path)?;
    let global_header = octx
        .format()
        .flags()
        .contains(ff::format::Flags::GLOBAL_HEADER);

    // Video encoder.
    let (vname, pix) = match opts.format {
        Format::Mp4 => ("h264_videotoolbox", Pixel::YUV420P),
        Format::ProRes => ("prores_ks", Pixel::YUV422P10LE),
    };
    let vcodec = encoder::find_by_name(vname)
        .ok_or_else(|| Error::Other(format!("this FFmpeg has no {vname} encoder")))?;
    let mut venc = codec::context::Context::new_with_codec(vcodec)
        .encoder()
        .video()?;
    venc.set_width(w as u32);
    venc.set_height(h as u32);
    venc.set_format(pix);
    venc.set_time_base(Rational(1, fps));
    venc.set_frame_rate(Some(Rational(fps, 1)));
    venc.set_colorspace(ff::color::Space::BT709);
    venc.set_color_range(ff::color::Range::MPEG);
    if opts.format == Format::Mp4 {
        venc.set_bit_rate(opts.mbps as usize * 1_000_000);
        venc.set_gop(fps as u32 * 2);
    }
    if global_header {
        venc.set_flags(codec::Flags::GLOBAL_HEADER);
    }
    let mut vopts = ff::Dictionary::new();
    if opts.format == Format::ProRes {
        vopts.set("profile", "3"); // HQ
        vopts.set("vendor", "apl0");
    }
    let mut venc = venc.open_with(vopts)?;
    let mut vstream = octx.add_stream(vcodec)?;
    vstream.set_parameters(&venc);
    vstream.set_time_base(Rational(1, fps));
    let vindex = vstream.index();

    // Audio encoder: stereo downmix at the DCP's rate.
    let rate = comp.sample_rate as i32;
    let mut audio = if has_sound {
        let (aname, afmt) = match opts.format {
            Format::Mp4 => ("aac", Sample::F32(SampleType::Planar)),
            Format::ProRes => ("pcm_s24le", Sample::I32(SampleType::Packed)),
        };
        let acodec = encoder::find_by_name(aname)
            .ok_or_else(|| Error::Other(format!("this FFmpeg has no {aname} encoder")))?;
        let mut aenc = codec::context::Context::new_with_codec(acodec)
            .encoder()
            .audio()?;
        aenc.set_rate(rate);
        aenc.set_channel_layout(ChannelLayout::STEREO);
        aenc.set_format(afmt);
        aenc.set_time_base(Rational(1, rate));
        if opts.format == Format::Mp4 {
            aenc.set_bit_rate(192_000);
        }
        if global_header {
            aenc.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let aenc = aenc.open()?;
        let mut astream = octx.add_stream(acodec)?;
        astream.set_parameters(&aenc);
        astream.set_time_base(Rational(1, rate));
        Some(AudioOut {
            index: astream.index(),
            frame_size: match aenc.frame_size() {
                0 => 2000,
                n => n as usize,
            },
            enc: aenc,
            pending: Vec::new(),
            written: 0,
            format: afmt,
        })
    } else {
        None
    };
    octx.write_header()?;

    let converter = DisplayConverter::new(Display::Rec709);
    let subs = if opts.burn_subtitles {
        comp.subtitles()
    } else {
        Default::default()
    };
    let decoder = OpenJpeg;
    const BATCH: u64 = 16;
    let mut start = 0;
    while start < total {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let end = (start + BATCH).min(total);
        let decoded: Vec<Result<Vec<u8>>> = (start..end)
            .into_par_iter()
            .map(|n| {
                let cs = comp.picture_frame(n)?;
                let xyz = decoder
                    .decode(&cs, reduce)
                    .map_err(|e| Error::Other(format!("frame {n}: {e}")))?;
                let (fw, fh) = (xyz.width() as usize, xyz.height() as usize);
                let mut rgba = converter.convert(&xyz);
                let t = n as f64 / comp.fps as f64;
                let active: Vec<_> = subs
                    .entries
                    .iter()
                    .filter(|e| e.start <= t && t < e.end)
                    .flat_map(|e| e.lines.iter().cloned())
                    .collect();
                if !active.is_empty() {
                    kdcp_subs::Burner::default().burn_rgba8(&mut rgba, fw, fh, &active);
                }
                // Crop to the even size the encoder was opened with.
                if fw != w || fh != h {
                    let mut cropped = Vec::with_capacity(w * h * 4);
                    for row in rgba.chunks(fw * 4).take(h) {
                        cropped.extend_from_slice(&row[..w * 4]);
                    }
                    rgba = cropped;
                }
                Ok(rgba)
            })
            .collect();
        for (i, rgba) in decoded.into_iter().enumerate() {
            let n = start + i as u64;
            let rgba = rgba?;
            let mut yuv = frame::Video::new(pix, w as u32, h as u32);
            fill_frame(&mut yuv, &rgba, w, h, opts.format);
            yuv.set_pts(Some(n as i64));
            venc.send_frame(&yuv)?;
            drain_video(&mut venc, &mut octx, vindex, fps)?;
            if let Some(a) = &mut audio
                && let Some(samples) = comp.sound_frame(n)?
            {
                a.push(&downmix(&samples, comp.channels as usize, 2));
                a.encode(&mut octx, false)?;
            }
        }
        start = end;
        progress(start, total);
    }
    venc.send_eof()?;
    drain_video(&mut venc, &mut octx, vindex, fps)?;
    if let Some(a) = &mut audio {
        a.encode(&mut octx, true)?;
    }
    octx.write_trailer()?;
    Ok(())
}

fn drain_video(
    enc: &mut encoder::Video,
    octx: &mut ff::format::context::Output,
    index: usize,
    fps: i32,
) -> Result<()> {
    let mut packet = ff::Packet::empty();
    while enc.receive_packet(&mut packet).is_ok() {
        packet.set_stream(index);
        let tb = octx
            .stream(index)
            .map_or(Rational(1, fps), |s| s.time_base());
        packet.rescale_ts(Rational(1, fps), tb);
        packet.write_interleaved(octx)?;
    }
    Ok(())
}

struct AudioOut {
    index: usize,
    frame_size: usize,
    enc: encoder::Audio,
    /// Interleaved stereo f32 waiting to fill a frame.
    pending: Vec<f32>,
    written: i64,
    format: Sample,
}

impl AudioOut {
    fn push(&mut self, stereo: &[f32]) {
        self.pending.extend_from_slice(stereo);
    }

    fn encode(&mut self, octx: &mut ff::format::context::Output, flush: bool) -> Result<()> {
        while self.pending.len() >= self.frame_size * 2 || (flush && !self.pending.is_empty()) {
            let n = (self.pending.len() / 2).min(self.frame_size);
            let chunk: Vec<f32> = self.pending.drain(..n * 2).collect();
            let mut f = frame::Audio::new(self.format, n, ChannelLayout::STEREO);
            f.set_rate(self.enc.rate());
            f.set_pts(Some(self.written));
            self.written += n as i64;
            match self.format {
                Sample::F32(_) => {
                    for ch in 0..2 {
                        let plane = f.plane_mut::<f32>(ch);
                        for (i, s) in chunk.chunks(2).enumerate() {
                            plane[i] = s[ch];
                        }
                    }
                }
                _ => {
                    let plane = f.plane_mut::<i32>(0);
                    for (i, s) in chunk.iter().enumerate() {
                        // 24-bit PCM in the top bits of an i32 (pcm_s24le takes s32 input).
                        plane[i] = ((s.clamp(-1.0, 1.0) * 8_388_607.0) as i32) << 8;
                    }
                }
            }
            self.enc.send_frame(&f)?;
            self.drain(octx)?;
        }
        if flush {
            self.enc.send_eof()?;
            self.drain(octx)?;
        }
        Ok(())
    }

    fn drain(&mut self, octx: &mut ff::format::context::Output) -> Result<()> {
        let mut packet = ff::Packet::empty();
        let rate = self.enc.rate() as i32;
        while self.enc.receive_packet(&mut packet).is_ok() {
            packet.set_stream(self.index);
            let tb = octx
                .stream(self.index)
                .map_or(Rational(1, rate), |s| s.time_base());
            packet.rescale_ts(Rational(1, rate), tb);
            packet.write_interleaved(octx)?;
        }
        Ok(())
    }
}
