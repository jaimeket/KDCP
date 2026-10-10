//! A demuxer and a decoder joined for one stream, with exact-frame seeking.

use crate::{Decoder, DecoderOptions, Frame, HwPolicy, open_decoder_opts};
use ketkino_core::{Error, Result, Timestamp};
use ketkino_format::{Demuxer, SeekMode, StreamInfo};
use std::collections::VecDeque;

pub struct StreamReader {
    demux: Box<dyn Demuxer>,
    dec: Box<dyn Decoder>,
    stream: StreamInfo,
    /// Frames decoded but not yet handed out.
    ready: VecDeque<Frame>,
    drained: bool,
    /// How many frames the last [`seek`](Self::seek) decoded and threw away on the way to its target.
    pub last_seek_discarded: usize,
    /// Where the previous audio frame ended, in samples at its rate (to keep audio contiguous).
    audio_end: Option<(f64, f64)>,
}

fn frame_pts(f: &Frame) -> Option<Timestamp> {
    match f {
        Frame::Video(v) => v.pts,
        Frame::Audio(a) => a.pts,
    }
}

impl StreamReader {
    /// Reads `stream` (an index into the demuxer's streams), consuming the demuxer.
    pub fn new(demux: Box<dyn Demuxer>, stream: usize) -> Result<Self> {
        Self::with_policy(demux, stream, HwPolicy::Auto)
    }

    pub fn with_policy(demux: Box<dyn Demuxer>, stream: usize, policy: HwPolicy) -> Result<Self> {
        Self::with_options(demux, stream, DecoderOptions { hw: policy, gpu_surfaces: false })
    }

    pub fn with_options(demux: Box<dyn Demuxer>, stream: usize, opts: DecoderOptions) -> Result<Self> {
        let info = demux.info().streams.get(stream).cloned().ok_or_else(|| Error::invalid("no such stream"))?;
        let dec = open_decoder_opts(&info, opts)?;
        Ok(StreamReader { demux, dec, stream: info, ready: VecDeque::new(), drained: false, last_seek_discarded: 0, audio_end: None })
    }

    /// Which decoder implementation is running.
    pub fn decoder_name(&self) -> &'static str {
        self.dec.name()
    }

    pub fn stream(&self) -> &StreamInfo {
        &self.stream
    }

    /// The next decoded frame in display order, or `None` at the end of the stream.
    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        loop {
            let Some(f) = self.next_raw()? else { return Ok(None) };
            let f = self.tidy_audio(f);
            let Some(f) = f else { continue };
            match self.limit_audio(f) {
                Some(f) => return Ok(Some(f)),
                // Past the end of the stream's playable length (end padding): skip the rest.
                None => continue,
            }
        }
    }

    /// Audio frames carry the container's timestamps, which can be coarser than a sample (Matroska
    /// counts in milliseconds). Consecutive frames are made contiguous when their timestamps agree
    /// within a tick, then anything before time zero (encoder delay) is cut. `None` drops a frame
    /// that is all delay.
    fn tidy_audio(&mut self, f: Frame) -> Option<Frame> {
        let Frame::Audio(mut a) = f else { return Some(f) };
        if let Some(pts) = a.pts {
            let tick = pts.time_base.as_f64();
            let (end, rate) = self.audio_end.unwrap_or((f64::NAN, 0.0));
            if rate == a.sample_rate as f64 {
                // Both in seconds: the previous frame's end against this frame's stated start.
                let gap = (end - pts.seconds()).abs();
                if gap <= tick.max(1.0 / a.sample_rate as f64) * 1.5 {
                    let ticks = (end / tick).round() as i64;
                    a.pts = Some(Timestamp::new(ticks, pts.time_base));
                }
            }
        }
        let start = a.pts.map(|p| p.seconds());
        let n = a.samples as f64;
        // Remember the end before trimming, as the timeline the container describes.
        let end = start.map(|s| s + n / a.sample_rate as f64);
        if !a.trim_before_zero() {
            self.audio_end = end.map(|e| (e, a.sample_rate as f64));
            return None;
        }
        self.audio_end = end.map(|e| (e, a.sample_rate as f64));
        Some(Frame::Audio(a))
    }

    /// Drops the part of an audio frame past the stream's duration (encoder padding that edit
    /// lists and gapless tags say not to play), and whole frames past it.
    fn limit_audio(&self, f: Frame) -> Option<Frame> {
        let (Frame::Audio(mut a), Some(d)) = (f.clone(), self.stream.duration) else { return Some(f) };
        let (Some(pts), true) = (a.pts, a.sample_rate > 0) else { return Some(f) };
        let left = ((d.seconds() - pts.seconds()) * a.sample_rate as f64).round();
        if left >= a.samples as f64 {
            return Some(f);
        }
        if left <= 0.0 {
            return None;
        }
        let bytes = a.format.bytes() * a.layout.channels() as usize;
        a.samples = left as usize;
        a.data.truncate(a.samples * bytes);
        Some(Frame::Audio(a))
    }

    fn next_raw(&mut self) -> Result<Option<Frame>> {
        loop {
            if let Some(f) = self.ready.pop_front() {
                return Ok(Some(f));
            }
            if let Some(f) = self.dec.receive()? {
                return Ok(Some(f));
            }
            if self.drained {
                return Ok(None);
            }
            match self.demux.read_packet()? {
                Some(p) if p.stream == self.stream.index => self.dec.send(Some(&p))?,
                Some(_) => {}
                None => {
                    self.dec.send(None)?;
                    self.drained = true;
                }
            }
        }
    }

    /// Positions the stream so that [`next_frame`](Self::next_frame) returns the frame shown at
    /// time `t`: the last frame whose time is at or before `t` (or the first frame, if `t`
    /// precedes it). Seeks to the previous key frame and decodes forward.
    pub fn seek(&mut self, t: Timestamp) -> Result<()> {
        self.demux.seek(self.stream.index, t, SeekMode::Exact)?;
        self.dec.flush();
        self.ready.clear();
        self.drained = false;
        self.last_seek_discarded = 0;
        self.audio_end = None;
        let mut previous: Option<Frame> = None;
        while let Some(f) = self.next_frame()? {
            let at = frame_pts(&f);
            if at.is_some_and(|a| a > t) {
                // Went one past: the frame before it is the one shown at `t`.
                match previous.take() {
                    Some(p) => {
                        self.ready.push_back(p);
                        self.ready.push_back(f);
                    }
                    None => self.ready.push_back(f),
                }
                return Ok(());
            }
            if previous.replace(f).is_some() {
                self.last_seek_discarded += 1;
            }
        }
        // Ran off the end: the last frame is the one shown.
        if let Some(p) = previous {
            self.ready.push_back(p);
        }
        Ok(())
    }
}
