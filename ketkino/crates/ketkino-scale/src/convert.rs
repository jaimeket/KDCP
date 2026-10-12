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
    /// Output format: `Rgb8`, `Rgba8`, `Rgb48`, `Rgba64`, or planar YUV (with alpha: `Yuva444p12`).
    pub format: PixelFormat,
    /// Output size; `None` keeps the source size.
    pub size: Option<(u32, u32)>,
    pub filter: Filter,
    /// Overrides the frame's own matrix (for files that tag it wrongly).
    pub matrix: Option<ColourMatrix>,
    /// Overrides the frame's own range.
    pub range: Option<ColourRange>,
    /// For YUV output: the range written. Default: the source's, or limited for RGB sources.
    pub out_range: Option<ColourRange>,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        ConvertOptions {
            siting: ChromaSiting::Left,
            crop: None,
            out_range: None,
            format: PixelFormat::Rgb48,
            size: None,
            filter: Filter::Bicubic,
            matrix: None,
            range: None,
        }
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

/// The matrix used for `frame`: the option's, else the frame's, else a guess from the primaries
/// and the height.
pub fn resolve_matrix(frame: &VideoFrame, opts: &ConvertOptions) -> ColourMatrix {
    let matrix = opts.matrix.unwrap_or(frame.colour.matrix);
    if matrix != ColourMatrix::Unspecified {
        matrix
    } else if frame.colour.primaries == ColourPrimaries::Bt2020 {
        ColourMatrix::Bt2020Ncl
    } else if frame.height >= 720 {
        ColourMatrix::Bt709
    } else {
        ColourMatrix::Bt601
    }
}

/// The constants for converting `frame` with `opts`: the matrix and range come from the options,
/// else the frame; when the frame doesn't say, BT.2020 primaries pick BT.2020, a height of 720 or
/// more picks BT.709 and anything smaller BT.601; the range defaults to limited.
pub fn yuv_coeffs(frame: &VideoFrame, opts: &ConvertOptions) -> Coeffs {
    let matrix = resolve_matrix(frame, opts);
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
    let planar_yuv_out = opts.format.is_yuv() && (opts.format.plane_count() == 3 || opts.format == PixelFormat::Yuva444p12);
    if !planar_yuv_out && !matches!(opts.format, PixelFormat::Rgb8 | PixelFormat::Rgba8 | PixelFormat::Rgb48 | PixelFormat::Rgba64) {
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

    // YUV to planar YUV with the same matrix and range: resample each plane at its own resolution
    // (chroma at the output's subsampling) and change the bit depth, with no trip through RGB. This
    // is what the GPU does too; the RGB path below averages chroma with a box filter, which cost
    // 15 dB on Cb/Cr going from 4:2:0 to 4:2:2.
    if let Mode::Yuv(k) = &mode
        && !k.identity
        && chans.len() == 3
        && opts.format.is_yuv()
        && opts.format.plane_count() == 3
    {
        let src_range = match opts.range.unwrap_or(src.colour.range) {
            ColourRange::Unspecified => ColourRange::Limited,
            r => r,
        };
        if opts.out_range.unwrap_or(src_range) == src_range {
            return Ok(yuv_direct(src, opts, &chans, dw, dh, resolve_matrix(src, opts), src_range));
        }
    }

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
    let rgb_peak = if wide_out { 65535.0f32 } else { 255.0 };
    let stride = dw * out_ch * opts.format.bytes_per_sample();
    let cw_scratch = chans.get(1).map_or(dw, |c| c.w).max(dw);

    // Row `y` as R, G, B in `0..=peak` (and alpha) in `s`.
    let compute = |y: usize, s: &mut Scratch, peak: f32| {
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
    };

    if opts.format.is_yuv() {
        return yuv_out(src, opts, dw, dh, cw_scratch, &compute);
    }
    let peak = rgb_peak;
    let mut data = vec![0u8; stride * dh];
    data.par_chunks_mut(stride).enumerate().for_each_init(
        || Scratch::new(dw, cw_scratch),
        |s, (y, row)| {
            compute(y, s, peak);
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

/// Planar YUV from YUV planes with the same matrix and range: each plane resampled to its output
/// size (when it differs, or a crop asks for it), then brought to the output bit depth.
fn yuv_direct(src: &VideoFrame, opts: &ConvertOptions, chans: &[Chan], dw: usize, dh: usize, matrix: ColourMatrix, range: ColourRange) -> VideoFrame {
    let fmt = opts.format;
    let (sx, sy) = fmt.chroma_shift();
    let (cw, ch) = (dw.div_ceil(1 << sx), dh.div_ceil(1 << sy));
    let (sd, od) = (src.format.bit_depth() as i32, fmt.bit_depth() as i32);
    let factor = 2f32.powi(od - sd);
    let maxv = ((1u32 << od) - 1) as f32;
    let bps = if od > 8 { 2 } else { 1 };
    let planes = chans
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let (tw, th) = if i == 0 { (dw, dh) } else { (cw, ch) };
            let scaled;
            let c = if (c.w, c.h) != (tw, th) || opts.crop.is_some() {
                scaled = c.resized(tw, th, opts.filter);
                &scaled
            } else {
                c
            };
            let stride = tw * bps;
            let mut data = vec![0u8; stride * th];
            data.par_chunks_mut(stride).enumerate().for_each_init(
                || vec![0f32; tw],
                |buf, (y, row)| {
                    c.row(y, buf);
                    for (x, v) in buf.iter().enumerate() {
                        let q = (v * factor).round().clamp(0.0, maxv) as u16;
                        if bps == 2 {
                            row[2 * x..2 * x + 2].copy_from_slice(&q.to_le_bytes());
                        } else {
                            row[x] = q as u8;
                        }
                    }
                },
            );
            Plane { data, stride }
        })
        .collect();
    VideoFrame {
        width: dw as u32,
        height: dh as u32,
        format: fmt,
        colour: ColourInfo { matrix, range, ..src.colour },
        pts: src.pts,
        duration: src.duration,
        sar: src.sar,
        interlaced: src.interlaced,
        top_field_first: src.top_field_first,
        data: FrameData::Cpu(Planes(planes)),
    }
}

/// Planar YUV output: rows come out as RGB in `0..=1`, go to Y'CbCr with the matrix, and chroma
/// is averaged down to the output's subsampling (box filter vertically, siting-aware horizontally).
fn yuv_out(
    src: &VideoFrame,
    opts: &ConvertOptions,
    dw: usize,
    dh: usize,
    scratch_w: usize,
    compute: &(dyn Fn(usize, &mut Scratch, f32) + Sync),
) -> Result<VideoFrame> {
    let fmt = opts.format;
    let (ssx, ssy) = fmt.chroma_shift();
    // An RGB source says "identity", which isn't a matrix to encode YUV with: use the option, else
    // the usual guess by size (the same rule as for untagged YUV).
    let matrix = if src.format.is_yuv() {
        resolve_matrix(src, opts)
    } else {
        match opts.matrix {
            Some(m) if m != ColourMatrix::Identity && m != ColourMatrix::Unspecified => m,
            _ => resolve_matrix(
                &VideoFrame { colour: ColourInfo { matrix: ColourMatrix::Unspecified, ..src.colour }, ..src.clone() },
                &ConvertOptions { matrix: None, ..opts.clone() },
            ),
        }
    };
    let (kr, kb) = match matrix {
        ColourMatrix::Bt601 => (0.299f32, 0.114f32),
        ColourMatrix::Bt2020Ncl => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    let (ku, kv) = (0.5 / (1.0 - kb), 0.5 / (1.0 - kr));
    let src_range = match opts.range.unwrap_or(src.colour.range) {
        ColourRange::Unspecified => ColourRange::Limited,
        r => r,
    };
    let out_range = opts.out_range.unwrap_or(if src.format.is_yuv() { src_range } else { ColourRange::Limited });
    let depth = fmt.bit_depth() as u32;
    let wide = depth > 8;
    let (cw, ch) = (dw.div_ceil(1 << ssx), dh.div_ceil(1 << ssy));
    let maxv = ((1u32 << depth) - 1) as f32;
    let sc = (1u32 << (depth - 8)) as f32;
    let (y_off, y_span, c_off, c_span) =
        if out_range == ColourRange::Full { (0.0, maxv, (1u32 << (depth - 1)) as f32, maxv) } else { (16.0 * sc, 219.0 * sc, 128.0 * sc, 224.0 * sc) };
    let bps = if wide { 2 } else { 1 };
    let (ystride, cstride) = (dw * bps, cw * bps);
    let mut planes = [vec![0u8; ystride * dh], vec![0u8; cstride * ch], vec![0u8; cstride * ch]];
    let group = 1usize << ssy;
    // Alpha (full range, the source's or opaque) as a fourth plane; without it, one byte per row
    // group so the planes still zip.
    let alpha = fmt.has_alpha();
    let (mut pa, achunk) = if alpha { (vec![0u8; ystride * dh], ystride * group) } else { (vec![0u8; dh.div_ceil(group)], 1) };
    let centre = opts.siting == ChromaSiting::Centre;
    let put = |out: &mut [u8], i: usize, v: f32| {
        let q = (v.clamp(0.0, maxv) + 0.5) as u16;
        if wide {
            out[i * 2..i * 2 + 2].copy_from_slice(&q.to_le_bytes());
        } else {
            out[i] = q as u8;
        }
    };
    let [py, pu, pv] = &mut planes;
    py.par_chunks_mut(ystride * group)
        .zip(pu.par_chunks_mut(cstride))
        .zip(pv.par_chunks_mut(cstride))
        .zip(pa.par_chunks_mut(achunk))
        .enumerate()
        .for_each_init(
            || (Scratch::new(dw, scratch_w), Scratch::new(dw, scratch_w), vec![0f32; dw], vec![0f32; dw]),
            |(s0, s1, cu, cv), (g, (((yrows, urow), vrow), arows))| {
                let rows = yrows.len() / ystride;
                cu.fill(0.0);
                cv.fill(0.0);
                for r in 0..rows {
                    let s = if r == 0 { &mut *s0 } else { &mut *s1 };
                    compute(g * group + r, s, 1.0);
                    let yrow = &mut yrows[r * ystride..(r + 1) * ystride];
                    for x in 0..dw {
                        let (rr, gg, bb) = (s.a[x], s.b[x], s.c[x]);
                        let y = kr * rr + kg * gg + kb * bb;
                        put(yrow, x, y_off + y_span * y);
                        cu[x] += ku * (bb - y) / rows as f32;
                        cv[x] += kv * (rr - y) / rows as f32;
                    }
                    if alpha {
                        let arow = &mut arows[r * ystride..(r + 1) * ystride];
                        for x in 0..dw {
                            put(arow, x, s.alpha[x] * maxv);
                        }
                    }
                }
                for i in 0..cw {
                    let at = |v: &[f32], x: usize| v[x.min(dw - 1)];
                    let (u, v) = if ssx == 0 {
                        (cu[i], cv[i])
                    } else if centre {
                        (0.5 * (at(cu, 2 * i) + at(cu, 2 * i + 1)), 0.5 * (at(cv, 2 * i) + at(cv, 2 * i + 1)))
                    } else {
                        let l = (2 * i).saturating_sub(1);
                        (0.25 * at(cu, l) + 0.5 * at(cu, 2 * i) + 0.25 * at(cu, 2 * i + 1), 0.25 * at(cv, l) + 0.5 * at(cv, 2 * i) + 0.25 * at(cv, 2 * i + 1))
                    };
                    put(urow, i, c_off + c_span * u);
                    put(vrow, i, c_off + c_span * v);
                }
            },
        );
    let colour = ColourInfo { matrix, range: out_range, ..src.colour };
    let [dy, du, dv] = planes;
    let mut out = vec![Plane { data: dy, stride: ystride }, Plane { data: du, stride: cstride }, Plane { data: dv, stride: cstride }];
    if alpha {
        out.push(Plane { data: pa, stride: ystride });
    }
    Ok(VideoFrame {
        width: dw as u32,
        height: dh as u32,
        format: fmt,
        colour,
        pts: src.pts,
        duration: src.duration,
        sar: src.sar,
        interlaced: src.interlaced,
        top_field_first: src.top_field_first,
        data: FrameData::Cpu(Planes(out)),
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
