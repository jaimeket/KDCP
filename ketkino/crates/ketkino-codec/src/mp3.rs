use crate::{Decoder, Frame, packet_time};
use ketkino_core::{AudioFrame, Packet, Rational, Result, Timestamp};
use ketkino_format::StreamInfo;
use nanomp3::DecodeError;
use std::collections::VecDeque;

/// MPEG audio (layers I–III) through `nanomp3`, a safe port of minimp3.
///
/// The decoder keeps its bit reservoir between frames, so packets must be sent in order. A frame
/// is only recognised once the following frames' headers are visible, so two packets are held
/// back until more arrive (or the stream ends). The output timeline never has gaps: a frame that can't
/// be decoded (bit-reservoir data missing right after a seek, or a corrupt frame) comes out as
/// silence of the frame's length, because callers that concatenate audio would otherwise drift
/// out of sync. (`puremp3`, used before, mis-decoded about 1 frame in 7 of real MP3 and never
/// recovered after a seek; GPUa.md, round 3.)
pub struct Mp3Decoder {
    dec: nanomp3::Decoder,
    /// Bytes sent and not yet decoded.
    buf: Vec<u8>,
    /// Where each pending packet starts in `buf`, and its time.
    starts: VecDeque<(usize, Option<Timestamp>)>,
    /// Where the next frame starts in time (in 1/sample-rate units), from the last one decoded.
    next: Option<Timestamp>,
    pcm: Vec<f32>,
    out: VecDeque<Frame>,
    /// Frames decoded since the start or the last flush; the first few may lack bit-reservoir
    /// data, which is expected and not counted as concealment.
    frames: u64,
    /// Sample frames put out as silence because they couldn't be decoded.
    concealed: u64,
}

impl Mp3Decoder {
    pub fn new(_s: &StreamInfo) -> Result<Self> {
        Ok(Mp3Decoder {
            dec: nanomp3::Decoder::new(),
            buf: Vec::new(),
            starts: VecDeque::new(),
            next: None,
            pcm: vec![0.0; nanomp3::MAX_SAMPLES_PER_FRAME],
            out: VecDeque::new(),
            frames: 0,
            concealed: 0,
        })
    }

    /// Decodes frames from the front of `buf` while two following packets are in view (all of
    /// them at the end of the stream). nanomp3 finds a frame by checking that the next header
    /// matches; for free format (no bit rate in the header) it measures the frame length from the
    /// next two headers, so two packets are held back, not one.
    fn decode_pending(&mut self, end: bool) {
        while !self.buf.is_empty() && (end || self.starts.len() > HELD_BACK) {
            let (used, result) = self.dec.decode(&self.buf, &mut self.pcm);
            if used == 0 {
                break; // needs more data
            }
            // A frame that starts where a packet starts takes the packet's time.
            let packet_time = match self.starts.front() {
                Some(&(0, t)) => t,
                _ => None,
            };
            match result {
                Ok(info) if info.samples_produced > 0 => {
                    let ch = info.channels.num() as usize;
                    let n = info.samples_produced;
                    let planes: Vec<Vec<f32>> = (0..ch).map(|c| self.pcm[..n * ch].iter().skip(c).step_by(ch).copied().collect()).collect();
                    self.emit(planes, info.sample_rate, packet_time);
                }
                Ok(_) => {}
                Err(e @ (DecodeError::ReservoirUnavailable(info) | DecodeError::Corrupt(info) | DecodeError::UnsupportedLayer(info))) => {
                    let n = samples_per_frame(info.layer, info.sample_rate);
                    let ch = info.channels.num() as usize;
                    // A frame's bit reservoir reaches back at most 511 bytes: a few frames after
                    // a start or a seek. Missing it there is normal (the caller pre-rolls).
                    if !matches!(e, DecodeError::ReservoirUnavailable(_)) || self.frames >= 4 {
                        self.concealed += n as u64;
                    }
                    self.emit(vec![vec![0.0; n]; ch], info.sample_rate, packet_time);
                }
                // Junk or tags between frames: skipped, no audio.
                Err(_) => {}
            }
            self.frames += 1;
            self.consume(used);
        }
    }

    fn emit(&mut self, planes: Vec<Vec<f32>>, rate: u32, packet_time: Option<Timestamp>) {
        let n = planes.first().map_or(0, Vec::len) as i64;
        let tb = Rational::new(1, rate as i64);
        let pts = packet_time.or(self.next);
        self.next = pts.map(|t| {
            let t = t.rescale(tb);
            Timestamp::new(t.value + n, tb)
        });
        self.out.push_back(Frame::Audio(AudioFrame::from_planar_f32(&planes, rate, pts)));
    }

    /// Drops `n` decoded bytes from the front of `buf`, and the packet starts they passed.
    fn consume(&mut self, n: usize) {
        self.buf.drain(..n.min(self.buf.len()));
        while let Some(&(s, _)) = self.starts.front() {
            if s < n {
                // A packet that started inside the consumed bytes: if the next frame doesn't
                // start on a packet boundary, its time is extrapolated from `next`.
                self.starts.pop_front();
            } else {
                break;
            }
        }
        for (s, _) in &mut self.starts {
            *s -= n;
        }
    }
}

/// Packets kept undecoded until more arrive (see [`Mp3Decoder::decode_pending`]).
const HELD_BACK: usize = 2;

/// Samples per channel in one frame of `layer` at `rate` (MPEG-2/2.5 halve layer III's).
fn samples_per_frame(layer: u8, rate: u32) -> usize {
    match layer {
        1 => 384,
        3 if rate < 32_000 => 576,
        _ => 1152,
    }
}

impl Decoder for Mp3Decoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        match packet {
            Some(p) => {
                self.starts.push_back((self.buf.len(), packet_time(p)));
                self.buf.extend_from_slice(&p.data);
                self.decode_pending(false);
            }
            None => self.decode_pending(true),
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.dec = nanomp3::Decoder::new();
        self.buf.clear();
        self.starts.clear();
        self.next = None;
        self.out.clear();
        self.frames = 0;
    }

    fn concealed_samples(&self) -> u64 {
        self.concealed
    }
}
