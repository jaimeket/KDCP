//! Hardware decoding behind the common `Decoder` trait, with a software fallback.

use crate::{Decoder, Frame};
use ketkino_core::{Error, Packet, Result};
use ketkino_format::StreamInfo;
use ketkino_hw::{HwCodec, HwStream, VtDecoder};

/// How many packets are kept so a decoder that fails early can be replayed in software.
const REPLAY_LIMIT: usize = 64;

/// A hardware decoder that hands over to a software one if the hardware fails before producing
/// its first picture (a profile the chip can't take only shows up once data arrives).
pub struct HwDecoder {
    hw: Option<VtDecoder>,
    software: Option<Box<dyn Decoder>>,
    /// Packets since the start, until the first hardware picture comes out.
    replay: Option<Vec<Packet>>,
    stream: StreamInfo,
}

/// The hardware parameters for a stream, or `None` if the hardware path doesn't apply.
pub(crate) fn hw_stream(s: &StreamInfo) -> Option<HwStream> {
    let codec = match s.codec {
        ketkino_core::CodecId::H264 => HwCodec::H264,
        ketkino_core::CodecId::Hevc => HwCodec::Hevc,
        _ => return None,
    };
    let v = s.video.as_ref()?;
    // Raw Annex B streams (no configuration record, no timestamps) go to the software decoder.
    if s.extradata.is_empty() {
        return None;
    }
    Some(HwStream {
        codec,
        extradata: s.extradata.clone(),
        width: v.width,
        height: v.height,
        time_base: s.time_base,
        colour: v.colour,
        sar: v.sar,
        surfaces: false,
    })
}

impl HwDecoder {
    /// Opens a hardware session, or says why not.
    pub fn open(s: &StreamInfo, surfaces: bool) -> Result<Self> {
        let mut hs = hw_stream(s).ok_or_else(|| Error::unsupported("the hardware path doesn't apply to this stream"))?;
        hs.surfaces = surfaces;
        Ok(HwDecoder { hw: Some(VtDecoder::new(&hs)?), software: None, replay: Some(Vec::new()), stream: s.clone() })
    }

    /// Switches to software and replays what the hardware was given.
    fn fall_back(&mut self, why: &Error) -> Result<()> {
        log::warn!("hardware decoding failed ({why}); continuing in software");
        let mut sw = crate::open_software(&self.stream)?;
        for p in self.replay.take().unwrap_or_default() {
            sw.send(Some(&p))?;
        }
        self.hw = None;
        self.software = Some(sw);
        Ok(())
    }
}

impl Decoder for HwDecoder {
    fn name(&self) -> &'static str {
        if self.software.is_some() { "software (hardware declined)" } else { "VideoToolbox" }
    }

    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        if let Some(sw) = self.software.as_mut() {
            return sw.send(packet);
        }
        if let (Some(p), Some(r)) = (packet, self.replay.as_mut()) {
            if r.len() >= REPLAY_LIMIT {
                self.replay = None;
            } else {
                r.push(p.clone());
            }
        }
        let result = self.hw.as_mut().map_or(Ok(()), |h| h.send(packet));
        match (result, self.replay.is_some()) {
            (Err(e), true) => {
                self.fall_back(&e)?;
                if packet.is_none() {
                    self.software.as_mut().map_or(Ok(()), |sw| sw.send(None))?;
                }
                Ok(())
            }
            (r, _) => r,
        }
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        if let Some(sw) = self.software.as_mut() {
            return sw.receive();
        }
        let r = self.hw.as_mut().map_or(Ok(None), |h| h.receive());
        match r {
            Ok(Some(f)) => {
                self.replay = None; // the hardware works: no need to keep packets
                Ok(Some(Frame::Video(f)))
            }
            Ok(None) => Ok(None),
            Err(e) if self.replay.is_some() => {
                self.fall_back(&e)?;
                self.software.as_mut().map_or(Ok(None), |sw| sw.receive())
            }
            Err(e) => Err(e),
        }
    }

    fn flush(&mut self) {
        match (self.hw.as_mut(), self.software.as_mut()) {
            (_, Some(sw)) => sw.flush(),
            (Some(h), None) => {
                h.flush();
                // After a seek the first frames are new: allow a software retry again.
                self.replay = Some(Vec::new());
            }
            _ => {}
        }
    }
}
