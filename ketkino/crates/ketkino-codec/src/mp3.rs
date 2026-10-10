use crate::{Decoder, Frame, packet_time};
use ketkino_core::{AudioFrame, Error, Packet, Rational, Result, Timestamp};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};

/// Bytes handed over by `send`, read by the MP3 decoder.
#[derive(Clone, Default)]
struct Feed(Arc<Mutex<VecDeque<u8>>>);

impl Read for Feed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut q = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = buf.len().min(q.len());
        for b in buf.iter_mut().take(n) {
            *b = q.pop_front().unwrap_or(0);
        }
        Ok(n)
    }
}

/// MP3 (layer III) through `puremp3`. The decoder keeps its bit reservoir between frames, so
/// frames must be sent in order; after a seek, send a couple of frames before the target.
pub struct Mp3Decoder {
    feed: Feed,
    dec: puremp3::Mp3Decoder<Feed>,
    time_base: Rational,
    channels: u16,
    out: VecDeque<Frame>,
}

impl Mp3Decoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let feed = Feed::default();
        let channels = s.audio.as_ref().map_or(2, |a| a.channels);
        Ok(Mp3Decoder { dec: puremp3::Mp3Decoder::new(feed.clone()), feed, time_base: s.time_base, channels, out: VecDeque::new() })
    }
}

impl Decoder for Mp3Decoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        self.feed.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(p.data.iter().copied());
        let f = self.dec.next_frame().map_err(|e| Error::Invalid(format!("MP3: {e:?}")))?;
        // Anything the decoder left over belongs to no frame: drop it.
        self.feed.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        let n = f.num_samples;
        let planes: Vec<Vec<f32>> = (0..self.channels.min(2) as usize).map(|c| f.samples[c][..n].to_vec()).collect();
        let pts = packet_time(p).map(|t| Timestamp::new(t.value, self.time_base));
        let frame = AudioFrame::from_planar_f32(&planes, f.header.sample_rate.hz(), pts);
        self.out.push_back(Frame::Audio(frame));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.feed.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        self.dec = puremp3::Mp3Decoder::new(self.feed.clone());
    }
}
