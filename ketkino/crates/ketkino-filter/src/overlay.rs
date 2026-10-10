//! Burn-in: text drawn onto the picture (timecode, frame count, a name, a watermark).

use crate::VideoFilter;
use crate::font::{GLYPH_H, GLYPH_W, glyph};
use crate::geometry::to_planar;
use ketkino_core::{ColourRange, Error, FrameData, PixelFormat, Result, VideoFrame};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BurninPosition {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    BottomCentre,
}

/// Draws a line of text in white on a dark box. `text` may hold these fields:
/// `{tc}` timecode (`HH:MM:SS:FF`, from the frame's time and the frame rate),
/// `{frame}` frame number, `{time}` seconds.
pub struct Burnin {
    pub text: String,
    pub position: BurninPosition,
    /// Glyph height as a fraction of the picture height (0.03 is 3%).
    pub size: f32,
    /// Timecode of the first frame, in frames at `rate`.
    pub start_frame: i64,
    pub rate: (u32, u32),
    /// Time of frame `start_frame`, in seconds; the first frame's by default.
    origin: Option<f64>,
    count: i64,
}

impl Burnin {
    pub fn new(text: impl Into<String>, rate: (u32, u32)) -> Self {
        Burnin { text: text.into(), position: BurninPosition::BottomLeft, size: 0.04, start_frame: 0, rate, origin: None, count: 0 }
    }

    pub fn at(mut self, p: BurninPosition) -> Self {
        self.position = p;
        self
    }

    pub fn starting_at(mut self, frame: i64) -> Self {
        self.start_frame = frame;
        self
    }

    /// Counts frames from this time (seconds) instead of the first frame seen, so a part of a
    /// file is numbered like the whole.
    pub fn with_origin(mut self, seconds: f64) -> Self {
        self.origin = Some(seconds);
        self
    }

    fn expand(&mut self, f: &VideoFrame) -> String {
        let real = self.rate.0 as f64 / self.rate.1.max(1) as f64;
        let n = match f.pts {
            Some(p) => {
                let origin = *self.origin.get_or_insert(p.seconds());
                (self.start_frame + ((p.seconds() - origin) * real).round() as i64).max(0) as u64
            }
            None => (self.start_frame + self.count).max(0) as u64,
        };
        let fps = real.round().max(1.0) as u64;
        let tc = format!("{:02}:{:02}:{:02}:{:02}", n / fps / 3600, n / fps / 60 % 60, n / fps % 60, n % fps);
        let secs = f.pts.map_or(n as f64 / fps as f64, |p| p.seconds());
        self.text.replace("{tc}", &tc).replace("{frame}", &n.to_string()).replace("{time}", &format!("{secs:.3}"))
    }
}

/// A sample value at `bits` for a level in 0 to 1 on the frame's range.
fn level(v: f32, bits: u8, range: ColourRange, luma: bool) -> u16 {
    let s = (1u32 << (bits - 8)) as f32;
    let max = ((1u32 << bits) - 1) as f32;
    let code = match (range, luma) {
        (ColourRange::Full, _) => v * max,
        (_, true) => (16.0 + v * 219.0) * s,
        (_, false) => (16.0 + v * 224.0) * s,
    };
    code.round().clamp(0.0, max) as u16
}

impl VideoFilter for Burnin {
    fn name(&self) -> &'static str {
        "burnin"
    }

    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>> {
        let mut f = to_planar(frame)?;
        let text = self.expand(&f);
        self.count += 1;
        if text.is_empty() {
            return Ok(vec![f]);
        }
        let (fw, fh) = (f.width as usize, f.height as usize);
        let scale = ((fh as f32 * self.size) / GLYPH_H as f32).round().max(1.0) as usize;
        let (cw, ch) = ((GLYPH_W + 1) * scale, GLYPH_H * scale);
        let chars: Vec<char> = text.chars().collect();
        let (bw, bh) = (chars.len() * cw + 2 * scale, ch + 2 * scale);
        if bw > fw || bh > fh {
            return Ok(vec![f]);
        }
        let margin = fh / 40;
        let (bx, by) = match self.position {
            BurninPosition::TopLeft => (margin, margin),
            BurninPosition::TopRight => (fw - bw - margin.min(fw - bw), margin),
            BurninPosition::BottomLeft => (margin, fh - bh - margin.min(fh - bh)),
            BurninPosition::BottomRight => (fw - bw - margin.min(fw - bw), fh - bh - margin.min(fh - bh)),
            BurninPosition::BottomCentre => ((fw - bw) / 2, fh - bh - margin.min(fh - bh)),
        };
        let (bx, by) = ((bx & !1).min((fw - bw) & !1), (by & !1).min((fh - bh) & !1));
        let fmt = f.format;
        let bits = fmt.bit_depth();
        let range = f.colour.range;
        let wide = fmt.bytes_per_sample() == 2;
        let FrameData::Cpu(planes) = &mut f.data else { return Err(Error::invalid("burn-in needs a CPU frame")) };
        let set = |pl: &mut ketkino_core::Plane, x: usize, y: usize, v: u16| {
            if wide {
                let o = y * pl.stride + x * 2;
                pl.data[o..o + 2].copy_from_slice(&v.to_le_bytes());
            } else {
                pl.data[y * pl.stride + x] = v as u8;
            }
        };
        // Which pixels are text, which are box.
        let mut mask = vec![1u8; bw * bh]; // 1 box, 2 text
        for (i, c) in chars.iter().enumerate() {
            let g = glyph(*c);
            for (gy, row) in g.iter().enumerate() {
                for gx in 0..GLYPH_W {
                    if row >> (GLYPH_W - 1 - gx) & 1 == 1 {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let (x, y) = (scale + i * cw + gx * scale + dx, scale + gy * scale + dy);
                                mask[y * bw + x] = 2;
                            }
                        }
                    }
                }
            }
        }
        if fmt.is_yuv() {
            let (sx, sy) = fmt.chroma_shift();
            for y in 0..bh {
                for x in 0..bw {
                    let text_px = mask[y * bw + x] == 2;
                    let yv = level(if text_px { 1.0 } else { 0.05 }, bits, range, true);
                    set(&mut planes.0[0], bx + x, by + y, yv);
                    // One chroma sample per block, neutral grey.
                    if x % (1 << sx) == 0 && y % (1 << sy) == 0 && planes.0.len() >= 3 {
                        let mid = level(0.5, bits, range, false);
                        let mid = if range == ColourRange::Full { 1u16 << (bits - 1) } else { mid };
                        for p in 1..3 {
                            set(&mut planes.0[p], (bx + x) >> sx, (by + y) >> sy, mid);
                        }
                    }
                }
            }
        } else if matches!(fmt, PixelFormat::Rgb8 | PixelFormat::Rgb48 | PixelFormat::Rgba8 | PixelFormat::Rgba64) {
            let n = fmt.channels_in_plane(0);
            let max = ((1u32 << bits) - 1) as f32;
            for y in 0..bh {
                for x in 0..bw {
                    let v = if mask[y * bw + x] == 2 { max } else { 0.05 * max } as u16;
                    for c in 0..3.min(n) {
                        set(&mut planes.0[0], (bx + x) * n + c, by + y, v);
                    }
                }
            }
        } else {
            return Err(Error::unsupported(format!("burn-in on {fmt:?}")));
        }
        Ok(vec![f])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ketkino_core::ColourInfo;

    #[test]
    fn timecode_counts_frames() {
        let mut b = Burnin::new("{tc} F{frame}", (25, 1)).starting_at(25 * 3600 + 25 * 61 + 7);
        let mut f = VideoFrame::alloc(8, 8, PixelFormat::Gray8, ColourInfo::default());
        f.pts = None;
        assert_eq!(b.expand(&f), format!("01:01:01:07 F{}", 25 * 3600 + 25 * 61 + 7));
    }

    #[test]
    fn draws_white_text_on_a_dark_box() {
        let f = VideoFrame::alloc(320, 180, PixelFormat::Yuv420p8, ColourInfo::BT709_LIMITED);
        let mut f2 = f.clone();
        if let FrameData::Cpu(p) = &mut f2.data {
            p.0[0].data.fill(128);
        }
        let out = Burnin::new("00:00:00:00", (24, 1)).process(f2.clone()).unwrap().remove(0);
        let y = &out.cpu_planes().unwrap().0[0];
        assert!(y.data.contains(&235), "white text");
        assert!(y.data.iter().any(|&v| v < 30), "dark box");
        // The top half of the picture is untouched.
        assert!(y.data[..160 * y.stride].iter().all(|&v| v == 128));
    }

    #[test]
    fn text_that_does_not_fit_is_skipped() {
        let f = VideoFrame::alloc(16, 16, PixelFormat::Yuv420p8, ColourInfo::BT709_LIMITED);
        let out = Burnin::new("THIS IS FAR TOO LONG", (24, 1)).process(f.clone()).unwrap().remove(0);
        assert_eq!(out.cpu_planes().unwrap().0[0].data, f.cpu_planes().unwrap().0[0].data);
    }
}
