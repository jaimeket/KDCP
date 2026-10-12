//! Crop, pad and scale. Crop and pad copy bytes plane by plane, so they work on every pixel
//! format (including NV12 and P010); scale goes through `ketkino-scale`.

use crate::VideoFilter;
use ketkino_core::{ColourInfo, ColourMatrix, ColourRange, Error, FrameData, PixelFormat, Plane, Planes, Result, VideoFrame};
use ketkino_scale::{ConvertOptions, Filter, convert};

/// Chroma shift of plane `i`.
fn shift(fmt: PixelFormat, i: usize) -> (u32, u32) {
    if i == 0 || !fmt.is_yuv() {
        (0, 0)
    } else {
        let (x, y) = fmt.chroma_shift();
        (x as u32, y as u32)
    }
}

/// Bytes of one pixel of plane `i` (both chroma samples for NV12's interleaved plane).
fn elem(fmt: PixelFormat, i: usize) -> usize {
    fmt.bytes_per_sample() * fmt.channels_in_plane(i)
}

fn cpu(f: &VideoFrame) -> Result<VideoFrame> {
    f.to_cpu()
}

/// The planar equivalent of a biplanar format.
pub fn planar_of(fmt: PixelFormat) -> PixelFormat {
    match fmt {
        PixelFormat::Nv12 => PixelFormat::Yuv420p8,
        PixelFormat::P010 => PixelFormat::Yuv420p10,
        PixelFormat::Nv16 => PixelFormat::Yuv422p8,
        PixelFormat::P210 => PixelFormat::Yuv422p10,
        other => other,
    }
}

/// The frame in a planar format (a copy when it was biplanar, the frame itself otherwise).
pub fn to_planar(f: VideoFrame) -> Result<VideoFrame> {
    let f = cpu(&f)?;
    let target = planar_of(f.format);
    if target == f.format {
        return Ok(f);
    }
    convert(
        &f,
        &ConvertOptions {
            format: target,
            filter: Filter::Bilinear,
            matrix: Some(f.colour.matrix),
            range: Some(f.colour.range),
            out_range: Some(f.colour.range),
            ..Default::default()
        },
    )
    .map(|mut o| {
        o.colour = f.colour;
        o
    })
}

fn frame_from(src: &VideoFrame, width: u32, height: u32, planes: Vec<Plane>) -> VideoFrame {
    VideoFrame { width, height, data: FrameData::Cpu(Planes(planes)), ..src.clone() }
}

/// Cuts a rectangle out of the picture. The rectangle is clamped to the frame and, for
/// subsampled formats, snapped to whole chroma samples (the left and top edge down, the size up).
#[derive(Clone, Debug)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Crop { x, y, width, height }
    }

    /// A crop that takes `l`, `t`, `r`, `b` pixels off the four edges of a `w × h` picture.
    pub fn trim(w: u32, h: u32, l: u32, t: u32, r: u32, b: u32) -> Self {
        Crop { x: l, y: t, width: w.saturating_sub(l + r), height: h.saturating_sub(t + b) }
    }

    /// The part of a `w × h` frame this crop keeps, as `(x, y, width, height)`.
    pub fn rect(&self, fmt: PixelFormat, w: u32, h: u32) -> (u32, u32, u32, u32) {
        let (sx, sy) = if fmt.is_yuv() { fmt.chroma_shift() } else { (0, 0) };
        let (mx, my) = ((1u32 << sx) - 1, (1u32 << sy) - 1);
        let x = (self.x.min(w.saturating_sub(1))) & !mx;
        let y = (self.y.min(h.saturating_sub(1))) & !my;
        let cw = ((self.width.min(w - x)) + mx) & !mx;
        let ch = ((self.height.min(h - y)) + my) & !my;
        (x, y, cw.min(w - x).max(1), ch.min(h - y).max(1))
    }
}

impl VideoFilter for Crop {
    fn name(&self) -> &'static str {
        "crop"
    }

    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>> {
        let f = cpu(&frame)?;
        let fmt = f.format;
        let FrameData::Cpu(planes) = &f.data else { return Err(Error::invalid("crop needs a CPU frame")) };
        let (x, y, w, h) = self.rect(fmt, f.width, f.height);
        let mut out = Vec::with_capacity(planes.0.len());
        for (i, p) in planes.0.iter().enumerate() {
            let (sx, sy) = shift(fmt, i);
            let e = elem(fmt, i);
            let (px, py) = ((x >> sx) as usize, (y >> sy) as usize);
            let (pw, ph) = fmt.plane_size(i, w, h);
            let stride = pw as usize * e;
            let mut data = Vec::with_capacity(stride * ph as usize);
            for r in 0..ph as usize {
                let start = (py + r) * p.stride + px * e;
                data.extend_from_slice(&p.data[start..start + stride]);
            }
            out.push(Plane { data, stride });
        }
        Ok(vec![frame_from(&f, w, h, out)])
    }

    fn output_size(&self, input: (u32, u32)) -> (u32, u32) {
        // The exact size depends on the format; the common case (4:2:0 and 4:2:2 want even sizes).
        let w = self.width.min(input.0.saturating_sub(self.x)).max(1);
        let h = self.height.min(input.1.saturating_sub(self.y)).max(1);
        (((w + 1) & !1).min(input.0), ((h + 1) & !1).min(input.1))
    }
}

/// Puts the picture on a larger canvas, filled with a colour (letterbox and pillarbox bars).
#[derive(Clone, Debug)]
pub struct Pad {
    pub width: u32,
    pub height: u32,
    /// Where the picture's top-left corner goes; `None` centres it.
    pub at: Option<(u32, u32)>,
    /// Fill colour, 8-bit RGB (black by default).
    pub rgb: [u8; 3],
}

impl Pad {
    pub fn new(width: u32, height: u32) -> Self {
        Pad { width, height, at: None, rgb: [0, 0, 0] }
    }

    /// Where a `w × h` picture lands on the canvas, snapped to chroma samples.
    pub fn origin(&self, fmt: PixelFormat, w: u32, h: u32) -> (u32, u32) {
        let (sx, sy) = if fmt.is_yuv() { fmt.chroma_shift() } else { (0, 0) };
        let (x, y) = self.at.unwrap_or(((self.width.saturating_sub(w)) / 2, (self.height.saturating_sub(h)) / 2));
        (x & !((1 << sx) - 1), y & !((1 << sy) - 1))
    }
}

/// The code values of an RGB colour in `fmt`'s planes: one pattern of bytes per plane element.
fn fill_patterns(fmt: PixelFormat, colour: &ColourInfo, rgb: [u8; 3]) -> Vec<Vec<u8>> {
    let sample = |code: f64, bits: u8| -> u32 {
        let v = code.round().clamp(0.0, ((1u32 << bits) - 1) as f64) as u32;
        // 10-bit samples of P010/P210 sit in the high bits of 16.
        if matches!(fmt, PixelFormat::P010 | PixelFormat::P210) { v << (16 - bits) } else { v }
    };
    let put = |v: u32, out: &mut Vec<u8>| {
        if fmt.bytes_per_sample() == 2 {
            out.extend_from_slice(&(v as u16).to_le_bytes());
        } else {
            out.push(v as u8);
        }
    };
    let bits = fmt.bit_depth();
    let max = ((1u32 << bits) - 1) as f64;
    let (r, g, b) = (rgb[0] as f64 / 255.0, rgb[1] as f64 / 255.0, rgb[2] as f64 / 255.0);
    if !fmt.is_yuv() {
        let mut p = Vec::new();
        let comps = [r, g, b, 1.0];
        let n = fmt.channels_in_plane(0);
        for c in comps.iter().take(n) {
            put(sample(c * max, bits), &mut p);
        }
        return vec![p];
    }
    let (kr, kb) = match colour.matrix {
        ColourMatrix::Bt601 => (0.299, 0.114),
        ColourMatrix::Bt2020Ncl => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    };
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    let scale = (1u32 << (bits - 8)) as f64;
    let (y_code, c_code, c_mid) = if colour.range == ColourRange::Full {
        (y * max, cb * max + (max + 1.0) / 2.0, (max + 1.0) / 2.0)
    } else {
        (16.0 * scale + y * 219.0 * scale, 128.0 * scale + cb * 224.0 * scale, 128.0 * scale)
    };
    let _ = c_mid;
    let cr_code = if colour.range == ColourRange::Full { cr * max + (max + 1.0) / 2.0 } else { 128.0 * scale + cr * 224.0 * scale };
    let (yv, cbv, crv) = (sample(y_code, bits), sample(c_code, bits), sample(cr_code, bits));
    match fmt.plane_count() {
        2 => {
            let (mut p0, mut p1) = (Vec::new(), Vec::new());
            put(yv, &mut p0);
            put(cbv, &mut p1);
            put(crv, &mut p1);
            vec![p0, p1]
        }
        n => {
            let mut v: Vec<Vec<u8>> = [yv, cbv, crv]
                .iter()
                .map(|&s| {
                    let mut p = Vec::new();
                    put(s, &mut p);
                    p
                })
                .collect();
            if n == 4 {
                let mut a = Vec::new();
                put(sample(max, bits), &mut a);
                v.push(a);
            }
            v
        }
    }
}

impl VideoFilter for Pad {
    fn name(&self) -> &'static str {
        "pad"
    }

    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>> {
        let f = cpu(&frame)?;
        let fmt = f.format;
        let FrameData::Cpu(planes) = &f.data else { return Err(Error::invalid("pad needs a CPU frame")) };
        if self.width < f.width || self.height < f.height {
            return Err(Error::invalid(format!("pad to {}x{} is smaller than the {}x{} picture", self.width, self.height, f.width, f.height)));
        }
        let (ox, oy) = self.origin(fmt, f.width, f.height);
        let patterns = fill_patterns(fmt, &f.colour, self.rgb);
        let mut out = Vec::with_capacity(planes.0.len());
        for (i, p) in planes.0.iter().enumerate() {
            let (sx, sy) = shift(fmt, i);
            let e = elem(fmt, i);
            let (pw, ph) = fmt.plane_size(i, self.width, self.height);
            let (iw, ih) = fmt.plane_size(i, f.width, f.height);
            let stride = pw as usize * e;
            let pat = &patterns[i];
            let mut data = Vec::with_capacity(stride * ph as usize);
            for _ in 0..pw {
                data.extend_from_slice(pat);
            }
            let row: Vec<u8> = data.clone();
            data = row.iter().copied().cycle().take(stride * ph as usize).collect();
            let (px, py) = ((ox >> sx) as usize, (oy >> sy) as usize);
            for r in 0..ih as usize {
                let dst = (py + r) * stride + px * e;
                let src = r * p.stride;
                data[dst..dst + iw as usize * e].copy_from_slice(&p.data[src..src + iw as usize * e]);
            }
            out.push(Plane { data, stride });
        }
        Ok(vec![frame_from(&f, self.width, self.height, out)])
    }

    fn output_size(&self, _input: (u32, u32)) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Resizes the picture, staying in the frame's own pixel format where `ketkino-scale` can write
/// it (biplanar formats come out planar).
#[derive(Clone, Debug)]
pub struct Scale {
    pub width: u32,
    pub height: u32,
    pub filter: Filter,
}

impl Scale {
    pub fn new(width: u32, height: u32, filter: Filter) -> Self {
        Scale { width, height, filter }
    }
}

impl VideoFilter for Scale {
    fn name(&self) -> &'static str {
        "scale"
    }

    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>> {
        let f = cpu(&frame)?;
        if (f.width, f.height) == (self.width, self.height) {
            return Ok(vec![f]);
        }
        let format = match planar_of(f.format) {
            PixelFormat::Rgba64 | PixelFormat::Rgb48 | PixelFormat::Rgb8 | PixelFormat::Rgba8 => planar_of(f.format),
            PixelFormat::RgbaF16 => PixelFormat::Rgba64,
            PixelFormat::Gray8 => PixelFormat::Rgb8,
            PixelFormat::Gray16 => PixelFormat::Rgb48,
            PixelFormat::Yuva444p12 => PixelFormat::Yuv444p12,
            other => other,
        };
        let range = f.colour.range;
        let mut out = convert(
            &f,
            &ConvertOptions {
                format,
                size: Some((self.width, self.height)),
                filter: self.filter,
                matrix: Some(f.colour.matrix),
                range: Some(range),
                out_range: Some(range),
                ..Default::default()
            },
        )?;
        out.colour = if format.is_yuv() { f.colour } else { out.colour };
        Ok(vec![out])
    }

    fn output_size(&self, _input: (u32, u32)) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitMode {
    /// The whole picture inside the box, bars where the shapes differ.
    Letterbox,
    /// The box filled, the parts of the picture outside it cut off.
    Fill,
}

/// Makes the picture fit a `width × height` box without distorting it (the source's pixel
/// aspect ratio is taken into account). The output has square pixels.
#[derive(Clone, Debug)]
pub struct Fit {
    pub width: u32,
    pub height: u32,
    pub mode: FitMode,
    pub filter: Filter,
    pub rgb: [u8; 3],
}

impl Fit {
    pub fn new(width: u32, height: u32, mode: FitMode, filter: Filter) -> Self {
        Fit { width, height, mode, filter, rgb: [0, 0, 0] }
    }
}

/// Where [`Fit`] puts a picture: the part of the source used (`Fill`), the size it is scaled to
/// and its corner in the box (`Letterbox`; the rest is the fill colour).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub crop: Option<(u32, u32, u32, u32)>,
    pub size: (u32, u32),
    pub at: (u32, u32),
}

impl Fit {
    /// The placement of a `w` x `h` picture with sample aspect ratio `sar` in `fmt`; what
    /// [`process`](VideoFilter::process) does, for callers that scale elsewhere (on the GPU).
    pub fn placement(&self, w: u32, h: u32, sar: ketkino_core::Rational, fmt: PixelFormat) -> Placement {
        let (fw, fh) = (w as f64, h as f64);
        let sar = if sar.num > 0 { sar.as_f64() } else { 1.0 };
        let display_w = fw * sar;
        let (bw, bh) = (self.width as f64, self.height as f64);
        let even = |v: f64| ((v.round() as u32).max(2)) & !1;
        match self.mode {
            FitMode::Letterbox => {
                let s = (bw / display_w).min(bh / fh);
                let size = (even(display_w * s).min(self.width), even(fh * s).min(self.height));
                let pad = Pad { width: self.width, height: self.height, at: None, rgb: self.rgb };
                Placement { crop: None, size, at: pad.origin(fmt, size.0, size.1) }
            }
            FitMode::Fill => {
                // The part of the source with the box's shape, in source pixels.
                let (cw, ch) = if display_w / fh > bw / bh { ((fh * bw / bh / sar).round(), fh) } else { (fw, (display_w * bh / bw).round()) };
                let (cw, ch) = (even(cw).min(w), even(ch).min(h));
                // On whole chroma samples, as `Crop` does.
                let crop = Crop::new((w - cw) / 2, (h - ch) / 2, cw, ch).rect(fmt, w, h);
                Placement { crop: Some(crop), size: (self.width, self.height), at: (0, 0) }
            }
        }
    }
}

impl VideoFilter for Fit {
    fn name(&self) -> &'static str {
        match self.mode {
            FitMode::Letterbox => "fit",
            FitMode::Fill => "fill",
        }
    }

    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>> {
        let f = cpu(&frame)?;
        let p = self.placement(f.width, f.height, f.sar, f.format);
        let mut out = match p.crop {
            Some((x, y, cw, ch)) => {
                let cropped = Crop::new(x, y, cw, ch).process(f)?.remove(0);
                Scale::new(p.size.0, p.size.1, self.filter).process(cropped)?.remove(0)
            }
            None => {
                let scaled = Scale::new(p.size.0, p.size.1, self.filter).process(f)?.remove(0);
                if p.size == (self.width, self.height) {
                    scaled
                } else {
                    Pad { width: self.width, height: self.height, at: Some(p.at), rgb: self.rgb }.process(scaled)?.remove(0)
                }
            }
        };
        out.sar = ketkino_core::Rational::new(1, 1);
        Ok(vec![out])
    }

    fn output_size(&self, _input: (u32, u32)) -> (u32, u32) {
        (self.width, self.height)
    }

    fn output_sar(&self, _input: ketkino_core::Rational) -> ketkino_core::Rational {
        ketkino_core::Rational::new(1, 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(fmt: PixelFormat, w: u32, h: u32) -> VideoFrame {
        let mut f = VideoFrame::alloc(w, h, fmt, ColourInfo::BT709_LIMITED);
        if let FrameData::Cpu(p) = &mut f.data {
            for (i, pl) in p.0.iter_mut().enumerate() {
                for (n, b) in pl.data.iter_mut().enumerate() {
                    *b = (n * 7 + i * 31) as u8;
                }
            }
        }
        f
    }

    fn plane(f: &VideoFrame, i: usize) -> &Plane {
        &f.cpu_planes().unwrap().0[i]
    }

    #[test]
    fn crop_matches_the_source_pixels() {
        let f = gradient(PixelFormat::Yuv420p8, 16, 8);
        let out = Crop::new(4, 2, 8, 4).process(f.clone()).unwrap().remove(0);
        assert_eq!((out.width, out.height), (8, 4));
        assert_eq!(plane(&out, 0).data[0], plane(&f, 0).data[2 * 16 + 4]);
        assert_eq!(plane(&out, 1).data[0], plane(&f, 1).data[8 + 2]);
        assert_eq!(plane(&out, 1).stride, 4);
    }

    #[test]
    fn crop_snaps_to_chroma_samples() {
        let f = gradient(PixelFormat::Yuv420p8, 16, 8);
        let out = Crop::new(3, 1, 5, 3).process(f).unwrap().remove(0);
        assert_eq!((out.width, out.height), (6, 4));
    }

    #[test]
    fn crop_biplanar() {
        let f = gradient(PixelFormat::Nv12, 16, 8);
        let out = Crop::new(4, 2, 8, 4).process(f.clone()).unwrap().remove(0);
        assert_eq!(plane(&out, 1).stride, 8);
        assert_eq!(plane(&out, 1).data[0], plane(&f, 1).data[16 + 4]);
    }

    #[test]
    fn pad_centres_and_fills_black() {
        let mut f = VideoFrame::alloc(8, 4, PixelFormat::Yuv420p8, ColourInfo::BT709_LIMITED);
        if let FrameData::Cpu(p) = &mut f.data {
            p.0[0].data.fill(200);
        }
        let out = Pad::new(16, 8).process(f).unwrap().remove(0);
        assert_eq!((out.width, out.height), (16, 8));
        let y = plane(&out, 0);
        assert_eq!(y.data[0], 16, "limited-range black");
        assert_eq!(y.data[2 * 16 + 4], 200);
        assert_eq!(y.data[2 * 16 + 3], 16);
        assert_eq!(plane(&out, 1).data[0], 128);
    }

    #[test]
    fn pad_rgb_colour() {
        let f = VideoFrame::alloc(2, 2, PixelFormat::Rgb8, ColourInfo::default());
        let out = Pad { width: 4, height: 2, at: Some((2, 0)), rgb: [255, 0, 0] }.process(f).unwrap().remove(0);
        assert_eq!(&plane(&out, 0).data[..3], &[255, 0, 0]);
        assert_eq!(&plane(&out, 0).data[6..9], &[0, 0, 0]);
    }

    #[test]
    fn letterbox_keeps_the_shape() {
        let mut f = gradient(PixelFormat::Yuv420p8, 64, 36);
        f.sar = ketkino_core::Rational::new(1, 1);
        // 16:9 into 4:3: bars above and below.
        let out = Fit::new(64, 48, FitMode::Letterbox, Filter::Bilinear).process(f).unwrap().remove(0);
        assert_eq!((out.width, out.height), (64, 48));
        let y = plane(&out, 0);
        assert_eq!(y.data[0], 16, "bar");
        assert_eq!(y.data[(47) * 64], 16, "bar");
        assert_ne!(y.data[24 * 64 + 5], 16, "picture");
    }

    #[test]
    fn letterbox_uses_the_pixel_aspect_ratio() {
        // 720x576 anamorphic (SAR 64:45) is 16:9: it fills a 16:9 box exactly.
        let mut f = gradient(PixelFormat::Yuv420p8, 72, 58);
        f.sar = ketkino_core::Rational::new(64, 45);
        let out = Fit::new(128, 72, FitMode::Letterbox, Filter::Bilinear).process(f).unwrap().remove(0);
        let y = plane(&out, 0);
        // Pillarbox bars left and right of the 4:3-ish (1.27:1 display) picture... here 72*64/45 / 58 = 1.77.
        assert_ne!(y.data[36 * 128 + 2], 16);
        assert_eq!(out.sar, ketkino_core::Rational::new(1, 1));
    }

    #[test]
    fn fill_crops_to_the_box() {
        let f = gradient(PixelFormat::Yuv420p8, 64, 36);
        let out = Fit::new(32, 32, FitMode::Fill, Filter::Bilinear).process(f).unwrap().remove(0);
        assert_eq!((out.width, out.height), (32, 32));
    }

    #[test]
    fn scale_keeps_the_format() {
        let f = gradient(PixelFormat::Yuv420p10, 32, 16);
        let out = Scale::new(16, 8, Filter::Bilinear).process(f).unwrap().remove(0);
        assert_eq!((out.width, out.height, out.format), (16, 8, PixelFormat::Yuv420p10));
    }
}
