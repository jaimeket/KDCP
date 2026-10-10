use crate::{Decoder, Frame};
use ketkino_core::{AudioFrame, ChannelLayout, Error, Packet, Rational, Result, SampleFormat, Timestamp};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

/// FLAC, a frame per packet (native files, Matroska, MP4, Ogg). Output is 16-bit up to 16-bit
/// sources, 24-bit packed up to 24, else 32-bit.
pub struct FlacDecoder {
    time_base: Rational,
    sample_rate: u32,
    channels: u16,
    format: SampleFormat,
    bits: u32,
    out: VecDeque<Frame>,
}

impl FlacDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let a = s.audio.as_ref().ok_or_else(|| Error::invalid("FLAC stream without audio info"))?;
        let bits = a.bits_per_sample.unwrap_or(16) as u32;
        let format = match bits {
            0..=16 => SampleFormat::S16,
            17..=24 => SampleFormat::S24,
            _ => SampleFormat::S32,
        };
        Ok(FlacDecoder { time_base: s.time_base, sample_rate: a.sample_rate, channels: a.channels, format, bits, out: VecDeque::new() })
    }
}

impl Decoder for FlacDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let mut reader = claxon::frame::FrameReader::new(std::io::Cursor::new(&p.data[..]));
        let block = reader.read_next_or_eof(Vec::new()).map_err(|e| Error::Invalid(format!("FLAC: {e}")))?.ok_or_else(|| Error::invalid("empty FLAC frame"))?;
        let ch = block.channels();
        if ch as u16 != self.channels {
            return Err(Error::invalid("FLAC frame with a different channel count"));
        }
        let n = block.duration() as usize;
        // Samples arrive at their coded depth; scale up to the output container.
        let (shift, bytes): (i32, usize) = match self.format {
            SampleFormat::S16 => (16 - self.bits as i32, 2),
            SampleFormat::S24 => (24 - self.bits as i32, 3),
            _ => (32 - self.bits as i32, 4),
        };
        let mut data = Vec::with_capacity(n * ch as usize * bytes);
        for i in 0..n {
            for c in 0..ch {
                let v = block.sample(c, i as u32);
                let v = if shift >= 0 { v << shift } else { v >> -shift };
                data.extend_from_slice(&v.to_le_bytes()[..bytes]);
            }
        }
        self.out.push_back(Frame::Audio(AudioFrame {
            format: self.format,
            layout: ChannelLayout::from_count(ch as u16),
            sample_rate: self.sample_rate,
            samples: n,
            pts: Some(Timestamp::new(block.time() as i64, self.time_base)),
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
