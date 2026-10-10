use crate::audio_util::{aac_order, reorder};
use crate::{Decoder, Frame, packet_time};
use filmcraft_aac as fc;
use ketkino_core::{AudioFrame, Error, Packet, Rational, Result, Timestamp};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

/// AAC-LC. Raw access units (MP4, MKV) use the stream's AudioSpecificConfig; ADTS packets
/// (transport streams) configure the decoder from their own headers.
pub struct AacDecoder {
    dec: Option<fc::Decoder>,
    asc: Vec<u8>,
    time_base: Rational,
    out: VecDeque<Frame>,
}

fn err(e: fc::Error) -> Error {
    Error::Invalid(e.to_string())
}

impl AacDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let dec = (!s.extradata.is_empty()).then(|| fc::Decoder::new(&s.extradata).map_err(err)).transpose()?;
        Ok(AacDecoder { dec, asc: s.extradata.clone(), time_base: s.time_base, out: VecDeque::new() })
    }

    fn push(&mut self, planes: Vec<Vec<f32>>, pts: Option<Timestamp>) {
        let rate = self.dec.as_ref().map_or(0, |d| d.sample_rate());
        let order = aac_order(planes.len());
        let mut f = AudioFrame::from_planar_f32(&reorder(planes, &order), rate, pts);
        if f.trim_before_zero() {
            self.out.push_back(Frame::Audio(f));
        }
    }
}

impl Decoder for AacDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let pts = packet_time(p).map(|t| Timestamp::new(t.value, self.time_base));
        if self.asc.is_empty() {
            // ADTS: one packet may hold several frames; each carries its own header.
            let frames = fc::split_adts(&p.data).map_err(err)?;
            let dur = 1024i64;
            for (i, (h, payload)) in frames.iter().enumerate() {
                if self.dec.is_none() {
                    self.dec = Some(fc::Decoder::from_adts(h).map_err(err)?);
                }
                let planes = self.dec.as_mut().map(|d| d.decode(payload)).transpose().map_err(err)?.unwrap_or_default();
                let rate = self.dec.as_ref().map_or(48000, |d| d.sample_rate()) as i64;
                let t = pts.map(|t| {
                    // 90 kHz packet time plus the frames already decoded from this packet.
                    Timestamp::new(t.value + i as i64 * dur * t.time_base.den / rate, t.time_base)
                });
                self.push(planes, t);
            }
            return Ok(());
        }
        let planes = self.dec.as_mut().ok_or_else(|| Error::invalid("AAC decoder not configured"))?.decode(&p.data).map_err(err)?;
        self.push(planes, pts);
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        if let Some(d) = self.dec.as_mut() {
            d.reset();
        }
    }
}
