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
        Ok(StreamReader { demux, dec, stream: info, ready: VecDeque::new(), drained: false, last_seek_discarded: 0 })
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
