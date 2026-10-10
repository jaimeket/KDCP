//! Constant frame rate output from frames with their own times.

use crate::VideoFilter;
use ketkino_core::{Rational, Result, Timestamp, VideoFrame};

/// Each output frame shows the latest source frame at or before its centre, so frames are
/// repeated or dropped as the rates require. Output frames carry times in the output frame
/// duration (`k/rate`), counted from the first source frame (or from `origin`).
///
/// `range` limits the output to frames `start..end` of the count (a segment of a long encode);
/// frames before `start` are counted but not returned.
pub struct FrameRate {
    rate: Rational,
    frame_dur: f64,
    origin: Option<f64>,
    held: Option<VideoFrame>,
    next_out: u64,
    /// Time of the held frame and the gap before it, to know where the last frame ends.
    held_at: f64,
    gap: f64,
    start: u64,
    end: Option<u64>,
}

impl FrameRate {
    pub fn new(rate: Rational) -> Self {
        FrameRate { rate, frame_dur: rate.recip().as_f64(), origin: None, held: None, next_out: 0, held_at: 0.0, gap: 0.0, start: 0, end: None }
    }

    /// Where output frame 0 sits in the source's time, in seconds. By default it is the first
    /// frame's time.
    pub fn with_origin(mut self, seconds: f64) -> Self {
        self.origin = Some(seconds);
        self
    }

    /// Returns only output frames `start..end`.
    pub fn with_range(mut self, start: u64, end: Option<u64>) -> Self {
        self.start = start;
        self.end = end;
        self.next_out = start.min(self.next_out.max(start));
        self
    }

    /// True once the last wanted output frame has been produced.
    pub fn done(&self) -> bool {
        self.end.is_some_and(|e| self.next_out >= e)
    }

    pub fn rate(&self) -> Rational {
        self.rate
    }

    fn emit(&mut self, f: &VideoFrame, out: &mut Vec<VideoFrame>) {
        let k = self.next_out;
        self.next_out += 1;
        if k >= self.start && self.end.is_none_or(|e| k < e) {
            let tb = self.rate.recip();
            let mut f = f.clone();
            f.pts = Some(Timestamp::new((k - self.start) as i64, tb));
            f.duration = Some(Timestamp::new(1, tb));
            out.push(f);
        }
    }
}

impl VideoFilter for FrameRate {
    fn name(&self) -> &'static str {
        "fps"
    }

    fn process(&mut self, f: VideoFrame) -> Result<Vec<VideoFrame>> {
        let t = f.pts.map_or(0.0, |p| p.seconds());
        let origin = *self.origin.get_or_insert(t);
        let mut out = Vec::new();
        if let Some(h) = self.held.take() {
            while !self.done() && (self.next_out as f64 + 0.5) * self.frame_dur < t - origin - 1e-9 {
                self.emit(&h, &mut out);
            }
            self.held = Some(h);
        }
        if self.held_at < t {
            self.gap = t - self.held_at;
        }
        self.held_at = t;
        self.held = Some(f);
        Ok(out)
    }

    /// The last source frame is shown until the end of its own duration (the gap before it, when
    /// the frame doesn't say), but a stream that produced nothing gets one.
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let mut out = Vec::new();
        if let Some(h) = self.held.take() {
            let dur = h.duration.map(|d| d.seconds()).filter(|d| *d > 0.0).or(Some(self.gap).filter(|g| *g > 0.0)).unwrap_or(self.frame_dur);
            let end = self.held_at - self.origin.unwrap_or(0.0) + dur;
            while !self.done() && (self.next_out == 0 || (self.next_out as f64 + 0.5) * self.frame_dur < end - 1e-9) {
                self.emit(&h, &mut out);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ketkino_core::{ColourInfo, PixelFormat};

    fn frame(t: f64, tag: u8) -> VideoFrame {
        let mut f = VideoFrame::alloc(2, 2, PixelFormat::Gray8, ColourInfo::default());
        f.pts = Some(Timestamp::new((t * 1000.0).round() as i64, Rational::new(1, 1000)));
        if let ketkino_core::FrameData::Cpu(p) = &mut f.data {
            p.0[0].data[0] = tag;
        }
        f
    }

    fn tags(v: &[VideoFrame]) -> Vec<u8> {
        v.iter().map(|f| f.cpu_planes().unwrap().0[0].data[0]).collect()
    }

    fn run(rate: Rational, times: &[f64], range: Option<(u64, Option<u64>)>) -> Vec<VideoFrame> {
        let mut fr = FrameRate::new(rate);
        if let Some((s, e)) = range {
            fr = fr.with_range(s, e);
        }
        let mut out = Vec::new();
        for (i, t) in times.iter().enumerate() {
            out.extend(fr.process(frame(*t, i as u8)).unwrap());
        }
        out.extend(fr.flush().unwrap());
        out
    }

    #[test]
    fn halves_the_rate() {
        let times: Vec<f64> = (0..8).map(|i| i as f64 / 24.0).collect();
        let out = run(Rational::new(12, 1), &times, None);
        assert_eq!(out.len(), 4);
        assert_eq!(tags(&out), vec![0, 3, 5, 6]);
        assert_eq!(out[3].pts.unwrap().value, 3);
    }

    #[test]
    fn doubles_the_rate() {
        let times: Vec<f64> = (0..4).map(|i| i as f64 / 12.0).collect();
        let out = run(Rational::new(24, 1), &times, None);
        assert_eq!(tags(&out), vec![0, 0, 1, 1, 2, 2, 3, 3]);
    }

    #[test]
    fn a_segment_is_the_same_frames_as_the_whole() {
        let times: Vec<f64> = (0..30).map(|i| i as f64 / 30.0).collect();
        let whole = tags(&run(Rational::new(24, 1), &times, None));
        let seg = tags(&run(Rational::new(24, 1), &times, Some((8, Some(16)))));
        assert_eq!(seg, whole[8..16]);
        let tail = tags(&run(Rational::new(24, 1), &times, Some((16, None))));
        assert_eq!(tail, whole[16..]);
    }
}
