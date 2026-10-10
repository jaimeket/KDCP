//! Deinterlacing: a temporal and spatial interpolator of the yadif class, written from the idea
//! (keep one field, rebuild the other line by line from edge-directed spatial interpolation,
//! limited to what the neighbouring fields in time allow) rather than from any existing code.

use crate::VideoFilter;
use crate::geometry::to_planar;
use ketkino_core::{Error, FrameData, PixelFormat, Plane, Planes, Result, Timestamp, VideoFrame};
use rayon::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeintMode {
    /// One progressive frame per interlaced frame (the first field is kept).
    Frame,
    /// One progressive frame per field: twice the frame rate.
    Field,
}

/// One frame's planes as `u16` samples, for the interpolator.
struct Work {
    planes: Vec<(Vec<u16>, usize, usize)>,
    frame: VideoFrame,
}

impl Work {
    fn load(f: VideoFrame) -> Result<Work> {
        let f = to_planar(f)?;
        let FrameData::Cpu(p) = &f.data else { return Err(Error::invalid("deinterlace needs a CPU frame")) };
        if matches!(f.format, PixelFormat::Rgb8 | PixelFormat::Rgba8 | PixelFormat::Rgb48 | PixelFormat::Rgba64 | PixelFormat::RgbaF16) {
            return Err(Error::unsupported("deinterlacing RGB pictures"));
        }
        let wide = f.format.bytes_per_sample() == 2;
        let planes =
            p.0.iter()
                .enumerate()
                .map(|(i, pl)| {
                    let (w, h) = f.format.plane_size(i, f.width, f.height);
                    let (w, h) = (w as usize, h as usize);
                    let mut v = Vec::with_capacity(w * h);
                    for y in 0..h {
                        let row = &pl.data[y * pl.stride..];
                        if wide {
                            v.extend(row[..w * 2].as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes([b[0], b[1]])));
                        } else {
                            v.extend(row[..w].iter().map(|&b| b as u16));
                        }
                    }
                    (v, w, h)
                })
                .collect();
        Ok(Work { planes, frame: f })
    }
}

pub struct Deinterlace {
    mode: DeintMode,
    /// `Some(true)`: top field first. `None`: from each frame's flag.
    tff: Option<bool>,
    /// Pass progressive frames through untouched.
    only_interlaced: bool,
    prev: Option<Work>,
    cur: Option<Work>,
    out_rate_double: bool,
}

impl Deinterlace {
    pub fn new(mode: DeintMode) -> Self {
        Deinterlace { mode, tff: None, only_interlaced: true, prev: None, cur: None, out_rate_double: mode == DeintMode::Field }
    }

    pub fn top_field_first(mut self, tff: bool) -> Self {
        self.tff = Some(tff);
        self
    }

    /// Filter every frame, even those not flagged as interlaced.
    pub fn all_frames(mut self) -> Self {
        self.only_interlaced = false;
        self
    }

    /// Builds the progressive frame for `cur`, keeping the lines of one parity.
    /// `field` is 0 for the first field in time, 1 for the second.
    fn make(&self, prev: &Work, cur: &Work, next: &Work, field: usize) -> VideoFrame {
        let tff = self.tff.unwrap_or(cur.frame.top_field_first);
        // The kept lines: the top field's (even) when this field is the top one.
        let keep_odd = (field == 1) == tff;
        let planes: Vec<Plane> = cur
            .planes
            .iter()
            .enumerate()
            .map(|(i, (c, w, h))| {
                let (p, _, _) = &prev.planes[i];
                let (n, _, _) = &next.planes[i];
                let out = interpolate(p, c, n, *w, *h, keep_odd, field == 1);
                store(&out, *w, *h, cur.frame.format.bytes_per_sample() == 2)
            })
            .collect();
        let mut f = cur.frame.clone();
        f.data = FrameData::Cpu(Planes(planes));
        f.interlaced = false;
        f
    }

    fn emit(&mut self, next: Option<&Work>) -> Vec<VideoFrame> {
        let Some(cur) = self.cur.as_ref() else { return Vec::new() };
        if self.only_interlaced && !cur.frame.interlaced {
            return vec![cur.frame.clone()];
        }
        let prev = self.prev.as_ref().unwrap_or(cur);
        let next = next.unwrap_or(cur);
        let fields = if self.mode == DeintMode::Field { 2 } else { 1 };
        let mut out = Vec::new();
        for field in 0..fields {
            let mut f = self.make(prev, cur, next, field);
            if self.mode == DeintMode::Field {
                // The two fields are half a frame apart.
                if let (Some(t), Some(d)) = (cur.frame.pts, cur.frame.duration) {
                    let half = Timestamp::new(d.value, d.time_base);
                    let tb = ketkino_core::Rational::new(t.time_base.num, t.time_base.den * 2);
                    f.pts = Some(Timestamp::new(t.value * 2 + field as i64 * half.value, tb));
                    f.duration = Some(Timestamp::new(d.value, tb));
                } else if let Some(t) = cur.frame.pts {
                    f.pts = Some(t);
                }
            }
            out.push(f);
        }
        out
    }
}

fn store(v: &[u16], w: usize, h: usize, wide: bool) -> Plane {
    let e = if wide { 2 } else { 1 };
    let stride = w * e;
    let mut data = Vec::with_capacity(stride * h);
    for &s in v {
        if wide {
            data.extend_from_slice(&s.to_le_bytes());
        } else {
            data.push(s as u8);
        }
    }
    Plane { data, stride }
}

/// Rebuilds the lines that are not `keep_odd` (all lines of the other parity) of `cur`.
fn interpolate(prev: &[u16], cur: &[u16], next: &[u16], w: usize, h: usize, keep_odd: bool, second: bool) -> Vec<u16> {
    let mut out = cur.to_vec();
    if h < 3 || w < 3 {
        return out;
    }
    // `prev2`/`next2` are the frames that bracket the missing field in time: for the first
    // field of `cur`, the missing field's neighbours are `prev` and `cur`; for the second, `cur`
    // and `next`.
    let (p2, n2) = if second { (cur, next) } else { (prev, cur) };
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let missing = (y & 1 == 1) != keep_odd;
        if !missing {
            return;
        }
        // Rows above and below, within the picture (the kept lines are at y±1).
        let up = if y == 0 { 1.min(h - 1) } else { y - 1 };
        let dn = if y + 1 >= h { h.saturating_sub(2) } else { y + 1 };
        let up2 = if y < 2 { up } else { y - 2 };
        let dn2 = if y + 2 >= h { dn } else { y + 2 };
        let at = |s: &[u16], r: usize, x: isize| -> i32 { s[r * w + x.clamp(0, w as isize - 1) as usize] as i32 };
        for x in 0..w {
            let xi = x as isize;
            let c = at(cur, up, xi);
            let e = at(cur, dn, xi);
            let d = (at(p2, y, xi) + at(n2, y, xi)) >> 1;
            let td0 = (at(p2, y, xi) - at(n2, y, xi)).abs();
            let td1 = ((at(prev, up, xi) - c).abs() + (at(prev, dn, xi) - e).abs()) >> 1;
            let td2 = ((at(next, up, xi) - c).abs() + (at(next, dn, xi) - e).abs()) >> 1;
            let mut diff = (td0 >> 1).max(td1).max(td2);

            // Edge-directed spatial prediction: try the diagonals around the vertical.
            let score = |j: isize| -> i32 {
                (at(cur, up, xi - 1 + j) - at(cur, dn, xi - 1 - j)).abs()
                    + (at(cur, up, xi + j) - at(cur, dn, xi - j)).abs()
                    + (at(cur, up, xi + 1 + j) - at(cur, dn, xi + 1 - j)).abs()
            };
            let mut pred = (c + e) >> 1;
            let mut best = score(0);
            for dir in [-1isize, 1] {
                let s = score(dir);
                if s < best {
                    best = s;
                    pred = (at(cur, up, xi + dir) + at(cur, dn, xi - dir)) >> 1;
                    let s2 = score(2 * dir);
                    if s2 < best {
                        best = s2;
                        pred = (at(cur, up, xi + 2 * dir) + at(cur, dn, xi - 2 * dir)) >> 1;
                    }
                }
            }

            // Limit by what the neighbouring fields allow.
            let b = (at(p2, up2, xi) + at(n2, up2, xi)) >> 1;
            let f = (at(p2, dn2, xi) + at(n2, dn2, xi)) >> 1;
            let max = (d - e).max(d - c).max((b - c).min(f - e));
            let min = (d - e).min(d - c).min((b - c).max(f - e));
            diff = diff.max(min).max(-max);
            pred = pred.clamp(d - diff, d + diff);
            row[x] = pred.clamp(0, 65535) as u16;
        }
    });
    out
}

impl VideoFilter for Deinterlace {
    fn name(&self) -> &'static str {
        "deinterlace"
    }

    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>> {
        let next = Work::load(frame)?;
        // One frame of delay: `cur` needs its successor.
        let out = self.emit(Some(&next));
        self.prev = self.cur.take();
        self.cur = Some(next);
        Ok(out)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let out = self.emit(None);
        self.cur = None;
        self.prev = None;
        Ok(out)
    }

    fn output_size(&self, input: (u32, u32)) -> (u32, u32) {
        let _ = self.out_rate_double;
        input
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ketkino_core::{ColourInfo, Rational};

    /// Vertical bars moving sideways: the top field is captured at offset `top`, the bottom field
    /// `bot` pixels later in the picture.
    fn combed(w: u32, h: u32, top: u32, bot: u32) -> VideoFrame {
        let mut f = VideoFrame::alloc(w, h, PixelFormat::Yuv420p8, ColourInfo::BT709_LIMITED);
        f.interlaced = true;
        f.top_field_first = true;
        f.pts = Some(Timestamp::new(0, Rational::new(1, 25)));
        f.duration = Some(Timestamp::new(1, Rational::new(1, 25)));
        if let FrameData::Cpu(p) = &mut f.data {
            let stride = p.0[0].stride;
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let xs = x as u32 + if y % 2 == 1 { bot } else { top };
                    p.0[0].data[y * stride + x] = if (xs / 8).is_multiple_of(2) { 40 } else { 200 };
                }
            }
        }
        f
    }

    fn comb_energy(f: &VideoFrame) -> u64 {
        let p = &f.cpu_planes().unwrap().0[0];
        let mut e = 0u64;
        for y in 1..f.height as usize - 1 {
            for x in 0..f.width as usize {
                let a = p.data[(y - 1) * p.stride + x] as i64;
                let b = p.data[y * p.stride + x] as i64;
                let c = p.data[(y + 1) * p.stride + x] as i64;
                e += (a + c - 2 * b).unsigned_abs().pow(2);
            }
        }
        e
    }

    fn run(mode: DeintMode, frames: &[VideoFrame]) -> Vec<VideoFrame> {
        let mut d = Deinterlace::new(mode);
        let mut out = Vec::new();
        for f in frames {
            out.extend(d.process(f.clone()).unwrap());
        }
        out.extend(d.flush().unwrap());
        out
    }

    fn error_vs(a: &VideoFrame, b: &VideoFrame) -> u64 {
        let (a, b) = (&a.cpu_planes().unwrap().0[0], &b.cpu_planes().unwrap().0[0]);
        a.data.iter().zip(&b.data).map(|(x, y)| (*x as i64 - *y as i64).unsigned_abs()).sum()
    }

    #[test]
    fn removes_combing_from_moving_pictures() {
        // 8 pixels per frame, the bottom field 4 later.
        let frames: Vec<VideoFrame> = (0..4).map(|n| combed(64, 32, 8 * n, 8 * n + 4)).collect();
        let out = run(DeintMode::Frame, &frames);
        assert_eq!(out.len(), 4);
        assert!(!out[1].interlaced);
        let ideal = combed(64, 32, 8, 8);
        let (before, after) = (error_vs(&frames[1], &ideal), error_vs(&out[1], &ideal));
        assert!(after * 3 < before, "error against the true picture {before} -> {after}");
        assert!(comb_energy(&out[1]) * 3 < comb_energy(&frames[1]));
    }

    #[test]
    fn keeps_the_first_field_lines() {
        let frames: Vec<VideoFrame> = (0..3).map(|n| combed(32, 16, 8 * n, 8 * n + 4)).collect();
        let out = run(DeintMode::Frame, &frames);
        let (a, b) = (&frames[1].cpu_planes().unwrap().0[0], &out[1].cpu_planes().unwrap().0[0]);
        for y in (0..16).step_by(2) {
            assert_eq!(a.data[y * a.stride..y * a.stride + 32], b.data[y * b.stride..y * b.stride + 32], "top field line {y}");
        }
    }

    #[test]
    fn field_mode_doubles_the_frames() {
        let frames: Vec<VideoFrame> = (0..3).map(|n| combed(32, 16, 8 * n, 8 * n + 4)).collect();
        let out = run(DeintMode::Field, &frames);
        assert_eq!(out.len(), 6);
        assert!((out[1].pts.unwrap().seconds() - out[0].pts.unwrap().seconds() - 0.02).abs() < 1e-9);
    }

    #[test]
    fn static_pictures_are_unchanged() {
        let src = combed(32, 16, 0, 0);
        let out = run(DeintMode::Frame, &[src.clone(), src.clone(), src.clone()]);
        assert_eq!(error_vs(&src, &out[1]), 0);
    }

    #[test]
    fn progressive_frames_pass_through() {
        let mut src = combed(32, 16, 0, 4);
        src.interlaced = false;
        let out = run(DeintMode::Frame, &[src.clone(), src.clone()]);
        assert_eq!(error_vs(&src, &out[0]), 0);
    }
}
