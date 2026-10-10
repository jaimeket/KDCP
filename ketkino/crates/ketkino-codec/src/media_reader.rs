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

struct Lane {
    info: StreamInfo,
    dec: Box<dyn Decoder>,
    queue: VecDeque<Frame>,
    drained: bool,
    timeline: AudioTimeline,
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
            lanes.push(Lane { info, dec, queue: VecDeque::new(), drained: false, timeline: AudioTimeline::default() });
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
                    if let Some(f) = lane.timeline.tidy(f, lane.info.duration) {
                        lane.queue.push_back(f);
                    }
                }
                Ok(None) => return Ok(()),
                Err(e) if self.lenient => {
                    log::debug!("skipping a frame the decoder failed on: {e}");
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Reads one packet and decodes it (or drains every decoder at the end of the file).
    fn pump(&mut self) -> Result<()> {
        if self.eof {
            for l in 0..self.lanes.len() {
                if !self.lanes[l].drained {
                    let r = self.lanes[l].dec.send(None);
                    if let Err(e) = r
                        && !self.lenient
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
                        Err(e) if self.lenient => log::debug!("skipping a packet the decoder rejected: {e}"),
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
