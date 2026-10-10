use crate::{Decoder, Frame, packet_time};
use filmcraft_ac3 as fc;
use ketkino_core::{AudioFrame, Error, Packet, Rational, Result, Timestamp};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

/// AC-3 (not E-AC-3). Output is already in WAV channel order.
pub struct Ac3Decoder {
    dec: fc::Decoder,
    time_base: Rational,
    out: VecDeque<Frame>,
}

impl Ac3Decoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        Ok(Ac3Decoder { dec: fc::Decoder::new(), time_base: s.time_base, out: VecDeque::new() })
    }
}

impl Decoder for Ac3Decoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let pts = packet_time(p).map(|t| Timestamp::new(t.value, self.time_base));
        let d = self.dec.decode(&p.data).map_err(|e| Error::Invalid(e.to_string()))?;
        self.out.push_back(Frame::Audio(AudioFrame::from_planar_f32(&d.channels, d.header.sample_rate, pts)));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.dec = fc::Decoder::new();
    }
}
