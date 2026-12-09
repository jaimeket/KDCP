//! One demuxer feeding the decoders of several streams (a video and an audio stream, say), each
//! with its own queue, so a file is read once however many streams are decoded.

use crate::{Decoder, DecoderOptions, Frame, open_decoder_opts};
use ketkino_core::{Error, Result, StreamKind, Timestamp};
use ketkino_format::{Demuxer, SeekMode, StreamInfo};
use std::collections::VecDeque;

/// Keeps one stream's audio on a clean timeline (see [`AudioTimeline::tidy`]).
#[derive(Default)]
pub(crate) struct AudioTimeline {
    /// Where the previous audio frame ended: (seconds, sample rate).
    end: Option<(f64, f64)>,
}

impl AudioTimeline {
    pub(crate) fn reset(&mut self) {
        self.end = None;
    }

    /// The longest gap in the timestamps filled with silence; a longer jump is a discontinuity
    /// (a timestamp reset, a concatenated file), not missing audio.
    const MAX_GAP_SECONDS: f64 = 10.0;

    /// Sample frames missing between the previous frame's end and `a`'s start: a gap in the
    /// timestamps, as left by damaged or dropped packets. Jitter within 1.5 container ticks (or
    /// 2 ms) is not a gap.
    pub(crate) fn gap_before(&self, a: &ketkino_core::AudioFrame) -> usize {
        let (Some(pts), Some((end, rate))) = (a.pts, self.end) else { return 0 };
        if rate != a.sample_rate as f64 {
            return 0;
        }
        let gap = pts.seconds() - end;
        if gap <= (pts.time_base.as_f64() * 1.5).max(0.002) || gap > Self::MAX_GAP_SECONDS {
            return 0;
        }
        (gap * rate).round() as usize
    }

    /// Where the previous frame ended, in seconds.
    pub(crate) fn end_seconds(&self) -> Option<f64> {
        self.end.map(|e| e.0)
    }

    /// Audio frames carry the container's timestamps, which can be coarser than a sample (Matroska
    /// counts in milliseconds). Consecutive frames are made contiguous when their timestamps agree
    /// within a tick, then anything before time zero (encoder delay) is cut, and anything past the
    /// stream's duration (end padding). `None` drops a frame that is all delay or padding.
    pub(crate) fn tidy(&mut self, f: Frame, duration: Option<Timestamp>) -> Option<Frame> {
        let Frame::Audio(mut a) = f else { return Some(f) };
        if let Some(pts) = a.pts {
            let tick = pts.time_base.as_f64();
            let (end, rate) = self.end.unwrap_or((f64::NAN, 0.0));
            if rate == a.sample_rate as f64 {
                // The previous frame's end against this frame's stated start.
                let gap = (end - pts.seconds()).abs();
                if gap <= tick.max(1.0 / a.sample_rate as f64) * 1.5 {
                    a.pts = Some(Timestamp::new((end / tick).round() as i64, pts.time_base));
                }
            }
        }
        let start = a.pts.map(|p| p.seconds());
        // Remember the end before trimming, as the timeline the container describes.
        self.end = start.map(|s| (s + a.samples as f64 / a.sample_rate as f64, a.sample_rate as f64));
        if !a.trim_before_zero() {
            return None;
        }
        if let (Some(d), Some(pts)) = (duration, a.pts)
            && a.sample_rate > 0
        {
            let left = ((d.seconds() - pts.seconds()) * a.sample_rate as f64).round();
            if left <= 0.0 {
                return None;
            }
            if left < a.samples as f64 {
                let bytes = a.format.bytes() * a.layout.channels() as usize;
                a.samples = left as usize;
                a.data.truncate(a.samples * bytes);
            }
        }
        Some(Frame::Audio(a))
    }
}

/// Whether lenient reading must still fail on `e`: an unsupported audio stream (a codec or
/// profile the decoder lacks) is never skipped over, or it would play as silence. Once the stream
/// has decoded (`last_samples > 0`), "unsupported" is damaged data that happens to parse as a
/// feature the decoder lacks, and is concealed like any other damage. Video keeps the old
/// behaviour (any rejected packet is skipped).
fn fatal(e: &Error, lane: &Lane) -> bool {
    lane.info.kind == StreamKind::Audio && matches!(e, Error::Unsupported(_)) && lane.last_samples == 0
}

struct Lane {
    info: StreamInfo,
    dec: Box<dyn Decoder>,
    queue: VecDeque<Frame>,
    drained: bool,
    timeline: AudioTimeline,
    /// Audio sample frames put out as silence for packets the decoder rejected (lenient mode).
    concealed: u64,
    /// Samples in the last audio frame: the length of a rejected packet with no duration.
    last_samples: usize,
}

pub struct MediaReader {
    demux: Box<dyn Demuxer>,
    lanes: Vec<Lane>,
    eof: bool,
    /// Skip packets a decoder rejects (as FFmpeg does) instead of failing the read.
    pub lenient: bool,
}

impl MediaReader {
    /// Decodes `streams` (indices into the demuxer's streams), consuming the demuxer.
    pub fn new(mut demux: Box<dyn Demuxer>, streams: &[usize], opts: DecoderOptions) -> Result<Self> {
        let mut lanes = Vec::new();
        for &s in streams {
            let info = demux.info().streams.get(s).cloned().ok_or_else(|| Error::invalid("no such stream"))?;
            let dec = open_decoder_opts(&info, opts)?;
            lanes.push(Lane { info, dec, queue: VecDeque::new(), drained: false, timeline: AudioTimeline::default(), concealed: 0, last_samples: 0 });
        }
        demux.select(streams);
        Ok(MediaReader { demux, lanes, eof: false, lenient: false })
    }

    pub fn info(&self) -> &ketkino_format::MediaInfo {
        self.demux.info()
    }

    fn lane(&self, stream: usize) -> Result<usize> {
        self.lanes.iter().position(|l| l.info.index == stream).ok_or_else(|| Error::invalid("stream not selected"))
    }

    pub fn stream(&self, stream: usize) -> Result<&StreamInfo> {
        Ok(&self.lanes[self.lane(stream)?].info)
    }

    /// Audio sample frames of `stream` replaced by silence so far: frames its decoder couldn't
    /// decode, plus packets it rejected in lenient mode.
    pub fn concealed_samples(&self, stream: usize) -> u64 {
        self.lane(stream).map_or(0, |l| self.lanes[l].concealed + self.lanes[l].dec.concealed_samples())
    }

    /// Which decoder implementation runs `stream`.
    pub fn decoder_name(&self, stream: usize) -> &'static str {
        self.lane(stream).map_or("none", |l| self.lanes[l].dec.name())
    }

    /// The next decoded frame of `stream` in display order, or `None` at its end.
    pub fn next_frame(&mut self, stream: usize) -> Result<Option<Frame>> {
        let l = self.lane(stream)?;
        loop {
            if let Some(f) = self.lanes[l].queue.pop_front() {
                return Ok(Some(f));
            }
            if self.lanes[l].drained {
                return Ok(None);
            }
            self.pump()?;
        }
    }

    /// Moves everything `lane`'s decoder has ready into its queue.
    fn collect(&mut self, l: usize) -> Result<()> {
        let lane = &mut self.lanes[l];
        loop {
            match lane.dec.receive() {
                Ok(Some(f)) => {
                    if let Frame::Audio(a) = &f {
                        lane.last_samples = a.samples;
                        // A jump in the timestamps is audio that never arrived: fill it.
                        let gap = lane.timeline.gap_before(a);
                        if gap > 0 {
                            let mut s = ketkino_core::AudioFrame::silence(a.format, a.layout.clone(), a.sample_rate, gap);
                            let tb = a.pts.map(|p| p.time_base).unwrap_or(ketkino_core::Rational::new(1, a.sample_rate as i64));
                            s.pts = lane.timeline.end_seconds().map(|e| Timestamp::new((e / tb.as_f64()).round() as i64, tb));
                            lane.concealed += gap as u64;
                            if let Some(s) = lane.timeline.tidy(Frame::Audio(s), lane.info.duration) {
                                lane.queue.push_back(s);
                            }
                        }
                    }
                    if let Some(f) = lane.timeline.tidy(f, lane.info.duration) {
                        lane.queue.push_back(f);
                    }
                }
                Ok(None) => return Ok(()),
                Err(e) if self.lenient && !fatal(&e, lane) => {
                    log::debug!("skipping a frame the decoder failed on: {e}");
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Puts out silence for an audio packet the decoder rejected, as long as the packet (its
    /// duration, else the last frame's length), so audio read without timestamps stays in sync.
    fn conceal(&mut self, l: usize, p: &ketkino_core::Packet) {
        let lane = &mut self.lanes[l];
        let Some(a) = lane.info.audio.as_ref().filter(|a| a.sample_rate > 0 && a.channels > 0) else { return };
        let rate = a.sample_rate;
        let n = p.duration.map(|d| (d.seconds() * rate as f64).round() as usize).filter(|&n| n > 0).unwrap_or(lane.last_samples);
        if n == 0 {
            return;
        }
        let pts = p.pts.or(p.dts).map(|t| Timestamp::new(t.value, lane.info.time_base));
        let planes = vec![vec![0f32; n]; a.channels as usize];
        let f = Frame::Audio(ketkino_core::AudioFrame::from_planar_f32(&planes, rate, pts));
        lane.concealed += n as u64;
        if let Some(f) = lane.timeline.tidy(f, lane.info.duration) {
            lane.queue.push_back(f);
        }
    }

    /// Reads one packet and decodes it (or drains every decoder at the end of the file).
    fn pump(&mut self) -> Result<()> {
        if self.eof {
            for l in 0..self.lanes.len() {
                if !self.lanes[l].drained {
                    let r = self.lanes[l].dec.send(None);
                    if let Err(e) = r
                        && (!self.lenient || fatal(&e, &self.lanes[l]))
                    {
                        return Err(e);
                    }
                    self.collect(l)?;
                    self.lanes[l].drained = true;
                }
            }
            return Ok(());
        }
        match self.demux.read_packet() {
            Ok(Some(p)) => {
                if let Some(l) = self.lanes.iter().position(|l| l.info.index == p.stream) {
                    match self.lanes[l].dec.send(Some(&p)) {
                        Ok(()) => {}
                        Err(e) if self.lenient && !fatal(&e, &self.lanes[l]) => {
                            log::debug!("skipping a packet the decoder rejected: {e}");
                            self.conceal(l, &p);
                        }
                        Err(e) => return Err(e),
                    }
                    self.collect(l)?;
                }
            }
            Ok(None) => self.eof = true,
            Err(Error::Eof) => self.eof = true,
            Err(e) if self.lenient => {
                log::debug!("demuxer error ({e}); treating it as the end of the file");
                self.eof = true;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Repositions at the random-access point at or before `t` (decoders flushed, queues
    /// cleared). The next frames start there, before `t`; the caller discards up to its target.
    pub fn seek_raw(&mut self, t: Timestamp) -> Result<()> {
        let lead = self
            .lanes
            .iter()
            .find(|l| l.info.kind == StreamKind::Video)
            .or(self.lanes.first())
            .ok_or_else(|| Error::invalid("no streams selected"))?
            .info
            .index;
        self.demux.seek(lead, t, SeekMode::Exact)?;
        for lane in &mut self.lanes {
            lane.dec.flush();
            lane.queue.clear();
            lane.drained = false;
            lane.timeline.reset();
        }
        self.eof = false;
        Ok(())
    }
}
