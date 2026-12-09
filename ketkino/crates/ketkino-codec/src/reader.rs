//! A demuxer and a decoder joined for one stream, with exact-frame seeking.

use crate::media_reader::MediaReader;
use crate::{DecoderOptions, Frame, HwPolicy};
use ketkino_core::{Error, Result, Timestamp};
use ketkino_format::{Demuxer, StreamInfo};
use std::collections::VecDeque;

pub struct StreamReader {
    reader: MediaReader,
    stream: StreamInfo,
    /// Frames decoded but not yet handed out (after a seek).
    ready: VecDeque<Frame>,
    /// How many frames the last [`seek`](Self::seek) decoded and threw away on the way to its target.
    pub last_seek_discarded: usize,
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
        let reader = MediaReader::new(demux, &[stream], opts)?;
        Ok(StreamReader { reader, stream: info, ready: VecDeque::new(), last_seek_discarded: 0 })
    }

    /// Audio sample frames replaced by silence so far (see [`MediaReader::concealed_samples`]).
    pub fn concealed_samples(&self) -> u64 {
        self.reader.concealed_samples(self.stream.index)
    }

    /// Which decoder implementation is running.
    pub fn decoder_name(&self) -> &'static str {
        self.reader.decoder_name(self.stream.index)
    }

    pub fn stream(&self) -> &StreamInfo {
        &self.stream
    }

    /// The next decoded frame in display order, or `None` at the end of the stream.
    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        if let Some(f) = self.ready.pop_front() {
            return Ok(Some(f));
        }
        self.reader.next_frame(self.stream.index)
    }

    /// Positions the stream so that [`next_frame`](Self::next_frame) returns the frame shown at
    /// time `t`: the last frame whose time is at or before `t` (or the first frame, if `t`
    /// precedes it). Seeks to the previous key frame and decodes forward.
    pub fn seek(&mut self, t: Timestamp) -> Result<()> {
        self.reader.seek_raw(t)?;
        self.ready.clear();
        self.last_seek_discarded = 0;
        let mut previous: Option<Frame> = None;
        while let Some(f) = self.reader.next_frame(self.stream.index)? {
            if frame_pts(&f).is_some_and(|a| a > t) {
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
