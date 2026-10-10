use crate::{Decoder, Frame, packet_time};
use ketkino_core::{AudioFrame, ChannelLayout, CodecId, Error, Packet, Result, SampleFormat, Timestamp};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

/// Raw PCM to Ketkino's audio layout: interleaved, little endian.
pub struct PcmDecoder {
    format: SampleFormat,
    bytes: usize,
    big_endian: bool,
    unsigned8: bool,
    channels: u16,
    sample_rate: u32,
    time_base: ketkino_core::Rational,
    out: VecDeque<Frame>,
}

impl PcmDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let CodecId::Pcm { bits, float, big_endian, signed } = s.codec else { return Err(Error::invalid("not PCM")) };
        let format = match (bits, float) {
            (8, false) => SampleFormat::U8,
            (16, false) => SampleFormat::S16,
            (24, false) => SampleFormat::S24,
            (32, false) => SampleFormat::S32,
            (32, true) => SampleFormat::F32,
            (64, true) => SampleFormat::F64,
            _ => return Err(Error::unsupported(format!("{bits}-bit PCM (float: {float})"))),
        };
        let a = s.audio.as_ref().ok_or_else(|| Error::invalid("PCM stream without audio info"))?;
        Ok(PcmDecoder {
            format,
            bytes: format.bytes(),
            big_endian,
            unsigned8: bits == 8 && !signed,
            channels: a.channels.max(1),
            sample_rate: a.sample_rate,
            time_base: s.time_base,
            out: VecDeque::new(),
        })
    }
}

impl Decoder for PcmDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let frame_bytes = self.bytes * self.channels as usize;
        let usable = p.data.len() / frame_bytes * frame_bytes;
        let mut data = p.data[..usable].to_vec();
        if self.big_endian && self.bytes > 1 {
            data.chunks_exact_mut(self.bytes).for_each(|s| s.reverse());
        }
        // QuickTime `raw ` 8-bit is unsigned, which is also Ketkino's U8; signed 8-bit gets flipped to match.
        if self.format == SampleFormat::U8 && !self.unsigned8 {
            data.iter_mut().for_each(|b| *b ^= 0x80);
        }
        self.out.push_back(Frame::Audio(AudioFrame {
            format: self.format,
            layout: ChannelLayout::from_count(self.channels),
            sample_rate: self.sample_rate,
            samples: usable / frame_bytes,
            pts: packet_time(p).map(|t| Timestamp::new(t.value, self.time_base)),
            data,
        }));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
    }
}
