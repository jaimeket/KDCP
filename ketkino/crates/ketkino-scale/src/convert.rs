//! Pixel format conversion: YUV or RGB in, RGB out, optionally scaled on the way.

use crate::resample::{Filter, resize_plane};
use ketkino_core::{ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, Error, FrameData, PixelFormat, Plane, Planes, Result, VideoFrame};
use rayon::prelude::*;

/// Where chroma samples sit horizontally relative to their luma pair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChromaSiting {
    /// On the left luma sample (MPEG-2, H.264, HEVC: the usual case).
    #[default]
    Left,
    /// Between the two (JPEG, MPEG-1, WebM).
    Centre,
}

#[derive(Clone, Debug)]
pub struct ConvertOptions {
    pub siting: ChromaSiting,
    /// Converts only this part of the frame, `(x, y, width, height)` in luma pixels (clamped to
    /// the frame). With `size` the cropped part is what gets scaled. Chroma is cropped to the
    /// samples covering it, so an odd `x` or `y` shifts chroma by half a sample.
    pub crop: Option<(u32, u32, u32, u32)>,
    /// Output format: `Rgb8`, `Rgba8`, `Rgb48` or `Rgba64`.
    pub format: PixelFormat,
    /// Output size; `None` keeps the source size.
    pub size: Option<(u32, u32)>,
    pub filter: Filter,
    /// Overrides the frame's own matrix (for files that tag it wrongly).
    pub matrix: Option<ColourMatrix>,
    /// Overrides the frame's own range.
    pub range: Option<ColourRange>,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        ConvertOptions { siting: ChromaSiting::Left, crop: None, format: PixelFormat::Rgb48, size: None, filter: Filter::Bicubic, matrix: None, range: None }
    }
}

/// A plane of samples as stored in a frame: `step` samples per pixel (2 for NV12's chroma,
/// 3 or 4 for packed RGB) starting at sample `offset`, with the code in the top bits of 16-bit
/// storage when `shift` is non-zero (P010).
struct PlaneView<'a> {
    data: &'a [u8],
    stride: usize,
    /// The part of the plane that is viewed: first column and row, and width.
    x0: usize,
    y0: usize,
    w: usize,
    wide: bool,
    step: usize,
    offset: usize,
    shift: u32,
}

impl PlaneView<'_> {
    /// Row `y` as code values.
    fn row(&self, y: usize, out: &mut [f32]) {
        let n = self.w.min(out.len());
        let base = (y + self.y0) * self.stride;
        if !self.wide {
            let row = &self.data[base + self.x0 * self.step + self.offset..];
            if self.step == 1 {
                out[..n].iter_mut().zip(row).for_each(|(o, &s)| *o = s as f32);
            } else {
                out[..n].iter_mut().enumerate().for_each(|(i, o)| *o = row[i * self.step] as f32);
            }
        } else {
            let row = &self.data[base + (self.x0 * self.step + self.offset) * 2..];
            let shift = self.shift;
            if self.step == 1 {
                out[..n].iter_mut().zip(row.as_chunks::<2>().0).for_each(|(o, s)| *o = (u16::from_le_bytes(*s) >> shift) as f32);
            } else {
                out[..n].iter_mut().enumerate().for_each(|(i, o)| {
                    let at = i * self.step * 2;
                    *o = (u16::from_le_bytes([row[at], row[at + 1]]) >> shift) as f32;
                });
            }
        }
    }
}

/// One channel, either read straight from the frame or resampled to the output size.
struct Chan<'a> {
    w: usize,
    h: usize,
    raw: Option<PlaneView<'a>>,
    scaled: Vec<f32>,
}

impl Chan<'_> {
    fn row(&self, y: usize, out: &mut [f32]) {
        let y = y.min(self.h - 1);
        match &self.raw {
            Some(v) => v.row(y, out),
            None => out[..self.w].copy_from_slice(&self.scaled[y * self.w..(y + 1) * self.w]),
        }
    }

    fn resized(&self, w: usize, h: usize, filter: Filter) -> Chan<'static> {
        let src: Vec<f32> = match &self.raw {
            Some(v) => {
                let mut all = vec![0f32; self.w * self.h];
                all.par_chunks_mut(self.w).enumerate().for_each(|(y, r)| v.row(y, r));
                all
            }
            None => self.scaled.clone(),
        };
        Chan { w, h, raw: None, scaled: resize_plane(&src, self.w, self.h, w, h, filter) }
    }
}

enum Mode {
    Yuv(Coeffs),
    /// R, G, B (and optionally A) straight through; `in_max` is the source code range.
    Rgb {
        in_max: f32,
    },
}

/// YUV to RGB constants: with `y = (Y - y_off) * y_scale` and `u = (U - c_off) * c_scale` (and `v`
/// likewise), `R = y + rv*v`, `G = y - gu*u - gv*v`, `B = y + bu*u`, each in `0..=1`.
#[derive(Clone, Copy, Debug)]
pub struct Coeffs {
    pub y_off: f32,
    pub y_scale: f32,
    pub c_off: f32,
    pub c_scale: f32,
    pub rv: f32,
    pub gu: f32,
    pub gv: f32,
    pub bu: f32,
    /// Matrix is identity: planes are G, B, R.
    pub identity: bool,
}

/// The constants for converting `frame` with `opts`: the matrix and range come from the options,
/// else the frame; when the frame doesn't say, BT.2020 primaries pick BT.2020, a height of 720 or
/// more picks BT.709 and anything smaller BT.601; the range defaults to limited.
pub fn yuv_coeffs(frame: &VideoFrame, opts: &ConvertOptions) -> Coeffs {
    let matrix = opts.matrix.unwrap_or(frame.colour.matrix);
    let matrix = if matrix != ColourMatrix::Unspecified {
        matrix
    } else if frame.colour.primaries == ColourPrimaries::Bt2020 {
        ColourMatrix::Bt2020Ncl
    } else if frame.height >= 720 {
        ColourMatrix::Bt709
    } else {
        ColourMatrix::Bt601
    };
    let range = match opts.range.unwrap_or(frame.colour.range) {
        ColourRange::Unspecified => ColourRange::Limited,
        r => r,
    };
    coeffs(matrix, range, frame.format.bit_depth() as u32)
}

fn coeffs(matrix: ColourMatrix, range: ColourRange, depth: u32) -> Coeffs {
    let (kr, kb) = match matrix {
        ColourMatrix::Bt601 => (0.299f64, 0.114f64),
        ColourMatrix::Bt2020Ncl => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    let s = (1u32 << (depth - 8)) as f64;
    let full_max = ((1u32 << depth) - 1) as f64;
    let (y_off, y_scale, c_off, c_scale) = if range == ColourRange::Full {
        (0.0, 1.0 / full_max, (1u32 << (depth - 1)) as f64, 1.0 / full_max)
    } else {
        (16.0 * s, 1.0 / (219.0 * s), 128.0 * s, 1.0 / (224.0 * s))
    };
    Coeffs {
        y_off: y_off as f32,
        y_scale: y_scale as f32,
        c_off: c_off as f32,
        c_scale: c_scale as f32,
        rv: (2.0 * (1.0 - kr)) as f32,
        gu: (2.0 * kb * (1.0 - kb) / kg) as f32,
        gv: (2.0 * kr * (1.0 - kr) / kg) as f32,
        bu: (2.0 * (1.0 - kb)) as f32,
        identity: matrix == ColourMatrix::Identity,
    }
}

/// Scratch rows reused across a thread's rows.
struct Scratch {
    a: Vec<f32>,
    b: Vec<f32>,
    c: Vec<f32>,
    alpha: Vec<f32>,
    t1: Vec<f32>,
    t2: Vec<f32>,
}

impl Scratch {
    fn new(w: usize, cw: usize) -> Self {
        Scratch { a: vec![0.; w], b: vec![0.; w], c: vec![0.; w], alpha: vec![0.; w], t1: vec![0.; cw], t2: vec![0.; cw] }
    }
}

/// A chroma row at luma row `y`, upsampled to full width (`out.len() == w`). Chroma samples sit
/// at the left edge of their luma pair and between the two luma rows (MPEG-2 / H.264 siting).
fn chroma_row(ch: &Chan, y: usize, ssx: bool, ssy: bool, siting: ChromaSiting, tmp: &mut [f32], tmp2: &mut [f32], out: &mut [f32]) {
    let cw = ch.w;
    if !ssy {
        if !ssx {
            ch.row(y, out);
            return;
        }
        ch.row(y, tmp);
    } else {
        let j = y / 2;
        let (near, far) = if y.is_multiple_of(2) { (j, j.saturating_sub(1)) } else { (j, (j + 1).min(ch.h - 1)) };
        ch.row(near, tmp);
        ch.row(far, tmp2);
        tmp.iter_mut().zip(tmp2.iter()).for_each(|(a, b)| *a = 0.75 * *a + 0.25 * *b);
    }
    if !ssx {
        out.copy_from_slice(&tmp[..out.len()]);
        return;
    }
    for (x, o) in out.iter_mut().enumerate() {
        let i = x / 2;
        *o = match (siting, x % 2) {
            (ChromaSiting::Left, 0) => tmp[i],
            (ChromaSiting::Left, _) => 0.5 * (tmp[i] + tmp[(i + 1).min(cw - 1)]),
            (ChromaSiting::Centre, 0) => 0.75 * tmp[i] + 0.25 * tmp[i.saturating_sub(1)],
            (ChromaSiting::Centre, _) => 0.75 * tmp[i] + 0.25 * tmp[(i + 1).min(cw - 1)],
        };
    }
}

pub fn convert(src: &VideoFrame, opts: &ConvertOptions) -> Result<VideoFrame> {
    let FrameData::Cpu(planes) = &src.data else {
        return Err(Error::invalid("convert needs a CPU frame; download the hardware surface first"));
    };
    if !matches!(opts.format, PixelFormat::Rgb8 | PixelFormat::Rgba8 | PixelFormat::Rgb48 | PixelFormat::Rgba64) {
        return Err(Error::unsupported(format!("converting to {:?}", opts.format)));
    }
    let fmt = src.format;
    // The part of the frame to convert (the whole frame, or the crop clamped to it).
    let (rx, ry, w, h) = match opts.crop {
        Some((x, y, cw, ch)) => {
            let (x, y) = ((x as usize).min(src.width as usize), (y as usize).min(src.height as usize));
            (x, y, (cw as usize).min(src.width as usize - x), (ch as usize).min(src.height as usize - y))
        }
        None => (0, 0, src.width as usize, src.height as usize),
    };
    let (dw, dh) = opts.size.map_or((w, h), |(a, b)| (a as usize, b as usize));
    if w == 0 || h == 0 || dw == 0 || dh == 0 {
        return Err(Error::invalid("zero-sized frame"));
    }
    let wide = fmt.bytes_per_sample() == 2;
    let (sxs, sys) = if fmt.is_yuv() { fmt.chroma_shift() } else { (0, 0) };
    let view = |i: usize, vw: usize, step: usize, offset: usize| -> PlaneView {
        let (x0, y0) = if i == 0 { (rx, ry) } else { (rx >> sxs, ry >> sys) };
        PlaneView {
            data: &planes.0[i].data,
            stride: planes.0[i].stride,
            x0,
            y0,
            w: vw,
            wide,
            step,
            offset,
            shift: if matches!(fmt, PixelFormat::P010 | PixelFormat::P210) { 6 } else { 0 },
        }
    };

    // Channels in the order the mode wants: Y,U,V (with chroma at its own size) or R,G,B(,A).
    let (mut chans, mode, ssx, ssy) = match fmt {
        PixelFormat::Rgb8 | PixelFormat::Rgba8 | PixelFormat::Rgb48 | PixelFormat::Rgba64 => {
            let n = fmt.channels_in_plane(0);
            let chans = (0..n).map(|c| Chan { w, h, raw: Some(view(0, w, n, c)), scaled: Vec::new() }).collect::<Vec<_>>();
            (chans, Mode::Rgb { in_max: if wide { 65535.0 } else { 255.0 } }, false, false)
        }
        _ if fmt.is_yuv() || matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16) => {
            let (sx, sy) = fmt.chroma_shift();
            // The chroma samples covering the region.
            let (cw, ch) = if fmt.is_yuv() { ((rx + w).div_ceil(1 << sx) - (rx >> sx), (ry + h).div_ceil(1 << sy) - (ry >> sy)) } else { (0, 0) };
            let chans = match fmt {
                PixelFormat::Nv12 | PixelFormat::P010 | PixelFormat::Nv16 | PixelFormat::P210 => {
                    vec![
                        Chan { w, h, raw: Some(view(0, w, 1, 0)), scaled: Vec::new() },
                        Chan { w: cw, h: ch, raw: Some(view(1, cw, 2, 0)), scaled: Vec::new() },
                        Chan { w: cw, h: ch, raw: Some(view(1, cw, 2, 1)), scaled: Vec::new() },
                    ]
                }
                PixelFormat::Gray8 | PixelFormat::Gray16 => vec![Chan { w, h, raw: Some(view(0, w, 1, 0)), scaled: Vec::new() }],
                // Alpha is the fourth plane, full size.
                PixelFormat::Yuva444p12 => (0..4).map(|i| Chan { w, h, raw: Some(view(i, w, 1, 0)), scaled: Vec::new() }).collect(),
                _ => (0..3)
                    .map(|i| {
                        let (pw, ph) = if i == 0 { (w, h) } else { (cw, ch) };
                        Chan { w: pw, h: ph, raw: Some(view(i, pw, 1, 0)), scaled: Vec::new() }
                    })
                    .collect(),
            };
            (chans, Mode::Yuv(yuv_coeffs(src, opts)), sx == 1, sy == 1)
        }
        other => return Err(Error::unsupported(format!("converting from {other:?}"))),
    };

    // Scaling: resample each channel at its own size, so chroma is filtered at chroma resolution.
    // A crop is resampled too (identity taps when nothing is scaled): chroma regions don't always
    // match the output's chroma size, and the GPU path works the same way.
    if (dw, dh) != (w, h) || opts.crop.is_some() {
        let (dcw, dch) = (dw.div_ceil(1 + ssx as usize), dh.div_ceil(1 + ssy as usize));
        let is_yuv = matches!(mode, Mode::Yuv(_));
        chans =
            chans.iter().enumerate().map(|(i, c)| if is_yuv && i > 0 { c.resized(dcw, dch, opts.filter) } else { c.resized(dw, dh, opts.filter) }).collect();
    }

    let alpha_out = opts.format.has_alpha();
    let wide_out = opts.format.bytes_per_sample() == 2;
    let out_ch = opts.format.channels_in_plane(0);
    let peak = if wide_out { 65535.0f32 } else { 255.0 };
    let stride = dw * out_ch * opts.format.bytes_per_sample();
    let mut data = vec![0u8; stride * dh];
    let cw_scratch = chans.get(1).map_or(dw, |c| c.w).max(dw);

    data.par_chunks_mut(stride).enumerate().for_each_init(
        || Scratch::new(dw, cw_scratch),
        |s, (y, row)| {
            chans[0].row(y, &mut s.a);
            if chans.len() > 3 && matches!(mode, Mode::Yuv(_)) {
                chans[3].row(y, &mut s.alpha);
            }
            match &mode {
                Mode::Yuv(k) if chans.len() == 1 => {
                    // Grey: neutral chroma.
                    s.b.fill(k.c_off);
                    s.c.fill(k.c_off);
                }
                Mode::Yuv(_) => {
                    let Scratch { b, c, t1, t2, .. } = s;
                    chroma_row(&chans[1], y, ssx, ssy, opts.siting, t1, t2, b);
                    chroma_row(&chans[2], y, ssx, ssy, opts.siting, t1, t2, c);
                }
                Mode::Rgb { .. } => {
                    chans[1].row(y, &mut s.b);
                    chans[2].row(y, &mut s.c);
                    if chans.len() > 3 {
                        chans[3].row(y, &mut s.alpha);
                    }
                }
            }
            // To 0..peak.
            match &mode {
                Mode::Yuv(k) if k.identity && chans.len() > 1 => {
                    // Planes are G, B, R.
                    let (ys, yo) = (k.y_scale * peak, k.y_off);
                    for i in 0..dw {
                        let g = (s.a[i] - yo) * ys;
                        let b = (s.b[i] - yo) * ys;
                        let r = (s.c[i] - yo) * ys;
                        s.a[i] = r;
                        s.b[i] = g;
                        s.c[i] = b;
                    }
                }
                Mode::Yuv(k) => {
                    let ys = k.y_scale * peak;
                    let cs = k.c_scale * peak;
                    for i in 0..dw {
                        let y = (s.a[i] - k.y_off) * ys;
                        let u = (s.b[i] - k.c_off) * cs;
                        let v = (s.c[i] - k.c_off) * cs;
                        s.a[i] = y + k.rv * v;
                        s.b[i] = y - k.gu * u - k.gv * v;
                        s.c[i] = y + k.bu * u;
                    }
                }
                Mode::Rgb { in_max } => {
                    let g = peak / in_max;
                    for i in 0..dw {
                        s.a[i] *= g;
                        s.b[i] *= g;
                        s.c[i] *= g;
                    }
                    if chans.len() > 3 {
                        s.alpha.iter_mut().for_each(|v| *v *= g);
                    }
                }
            }
            if chans.len() > 3 && matches!(mode, Mode::Yuv(_)) {
                // Source alpha is full range at the source depth.
                let g = peak / ((1u32 << fmt.bit_depth()) - 1) as f32;
                s.alpha.iter_mut().for_each(|v| *v *= g);
            } else if alpha_out && !(matches!(mode, Mode::Rgb { .. }) && chans.len() > 3) {
                s.alpha.fill(peak);
            }
            write_row(row, s, dw, out_ch, wide_out, peak, alpha_out);
        },
    );

    let colour = ColourInfo { matrix: ColourMatrix::Identity, range: ColourRange::Full, ..src.colour };
    Ok(VideoFrame {
        width: dw as u32,
        height: dh as u32,
        format: opts.format,
        colour,
        pts: src.pts,
        duration: src.duration,
        sar: src.sar,
        interlaced: src.interlaced,
        top_field_first: src.top_field_first,
        data: FrameData::Cpu(Planes(vec![Plane { data, stride }])),
    })
}

fn write_row(row: &mut [u8], s: &Scratch, w: usize, out_ch: usize, wide: bool, peak: f32, alpha: bool) {
    let q = |v: f32| v.clamp(0.0, peak) + 0.5;
    if wide {
        for (i, px) in row.chunks_exact_mut(out_ch * 2).enumerate().take(w) {
            px[0..2].copy_from_slice(&(q(s.a[i]) as u16).to_le_bytes());
            px[2..4].copy_from_slice(&(q(s.b[i]) as u16).to_le_bytes());
            px[4..6].copy_from_slice(&(q(s.c[i]) as u16).to_le_bytes());
            if alpha {
                px[6..8].copy_from_slice(&(q(s.alpha[i]) as u16).to_le_bytes());
            }
        }
    } else {
        for (i, px) in row.chunks_exact_mut(out_ch).enumerate().take(w) {
            px[0] = q(s.a[i]) as u8;
            px[1] = q(s.b[i]) as u8;
            px[2] = q(s.c[i]) as u8;
            if alpha {
                px[3] = q(s.alpha[i]) as u8;
            }
        }
    }
}
