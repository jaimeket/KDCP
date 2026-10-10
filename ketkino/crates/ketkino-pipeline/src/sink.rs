//! Where encoded packets go: a muxer for the output file, or a part file for a piece of a
//! resumable encode.

use crate::parts::PartWriter;
use ketkino_core::{Error, Packet, Result, StreamKind};
use ketkino_format::{ContainerKind, MuxOptions, Muxer, StreamParams, create_muxer};
use std::path::{Path, PathBuf};

/// Receives packets in decode-time order across lanes (one lane per encoded stream).
pub trait PacketSink: Send {
    /// Called once, with every lane that has a stream, before the first packet.
    fn start(&mut self, lanes: &[(usize, StreamParams)]) -> Result<()>;
    fn write(&mut self, lane: usize, packet: Packet) -> Result<()>;
    /// The last word on each lane's stream (its presented length is known now).
    fn finish(&mut self, lanes: &[(usize, StreamParams)]) -> Result<u64>;
}

pub struct MuxSink {
    path: PathBuf,
    kind: ContainerKind,
    opts: MuxOptions,
    timecode: Option<String>,
    muxer: Option<Box<dyn Muxer>>,
    out: Vec<(usize, usize)>,
    written: u64,
}

impl MuxSink {
    pub fn new(path: &Path, kind: ContainerKind, opts: MuxOptions, timecode: Option<String>) -> Self {
        MuxSink { path: path.to_path_buf(), kind, opts, timecode, muxer: None, out: Vec::new(), written: 0 }
    }

    fn index(&self, lane: usize) -> Result<usize> {
        self.out.iter().find(|(l, _)| *l == lane).map(|(_, o)| *o).ok_or_else(|| Error::invalid("packet for a lane that has no stream"))
    }
}

impl PacketSink for MuxSink {
    fn start(&mut self, lanes: &[(usize, StreamParams)]) -> Result<()> {
        let mut m = create_muxer(&self.path, self.kind, self.opts.clone())?;
        for (lane, params) in lanes {
            let mut p = params.clone();
            if p.info.kind == StreamKind::Video && self.timecode.is_some() {
                p.info.start_timecode = self.timecode.clone();
            }
            self.out.push((*lane, m.add_stream(&p)?));
        }
        self.muxer = Some(m);
        Ok(())
    }

    fn write(&mut self, lane: usize, mut packet: Packet) -> Result<()> {
        packet.stream = self.index(lane)?;
        self.muxer.as_mut().ok_or_else(|| Error::invalid("muxer not started"))?.write_packet(&packet)?;
        self.written += 1;
        Ok(())
    }

    fn finish(&mut self, lanes: &[(usize, StreamParams)]) -> Result<u64> {
        let mut m = self.muxer.take().ok_or_else(|| Error::invalid("no packets were produced"))?;
        for (lane, params) in lanes {
            if let (Some(d), Ok(o)) = (params.info.duration, self.index(*lane)) {
                m.set_duration(o, d)?;
            }
        }
        m.finish()?;
        Ok(self.written)
    }
}

/// One lane's packets into a part file.
pub struct PartSink {
    path: PathBuf,
    writer: Option<PartWriter>,
}

impl PartSink {
    pub fn new(path: &Path) -> Self {
        PartSink { path: path.to_path_buf(), writer: None }
    }
}

impl PacketSink for PartSink {
    fn start(&mut self, _lanes: &[(usize, StreamParams)]) -> Result<()> {
        self.writer = Some(PartWriter::create(&self.path)?);
        Ok(())
    }

    fn write(&mut self, _lane: usize, packet: Packet) -> Result<()> {
        self.writer.as_mut().ok_or_else(|| Error::invalid("part not started"))?.write(&packet)
    }

    fn finish(&mut self, lanes: &[(usize, StreamParams)]) -> Result<u64> {
        let params = lanes.first().map(|(_, p)| p.clone()).ok_or_else(|| Error::invalid("part without a stream"))?;
        match self.writer.take() {
            Some(w) => w.finish(params),
            // No packets at all (a segment past the end): an empty part still says it is done.
            None => PartWriter::create(&self.path)?.finish(params),
        }
    }
}
