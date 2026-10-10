use crate::audio_util::{reorder, vorbis_order};
use crate::{Decoder, Frame, packet_time};
use filmcraft_opus as fc;
use ketkino_core::{AudioFrame, Error, Packet, Rational, Result, Timestamp};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

/// Opus decodes at 48 kHz. `extradata` is the `OpusHead` packet (Matroska); the pre-skip is
/// trimmed by the decoder.
pub struct OpusDecoder {
    dec: fc::Decoder,
    time_base: Rational,
    out: VecDeque<Frame>,
    /// The next frame out is the first of the stream, after the pre-skip: it starts at time zero.
    first: bool,
}

fn err(e: fc::Error) -> Error {
    Error::Invalid(e.to_string())
}

impl OpusDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        if s.extradata.is_empty() {
            return Err(Error::unsupported("Opus without an OpusHead (MP4 `dOps` isn't read yet)"));
        }
        let mut dec = fc::Decoder::new(&s.extradata).map_err(err)?;
        dec.set_trim_pre_skip(true);
        Ok(OpusDecoder { dec, time_base: s.time_base, out: VecDeque::new(), first: true })
    }
}

impl Decoder for OpusDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let planes = self.dec.decode(Some(&p.data)).map_err(err)?;
        if planes.first().is_none_or(Vec::is_empty) {
            return Ok(());
        }
        let order = vorbis_order(planes.len());
        let mut pts = packet_time(p).map(|t| Timestamp::new(t.value, self.time_base));
        if std::mem::take(&mut self.first) {
            pts = Some(Timestamp::new(0, self.time_base));
        }
        self.out.push_back(Frame::Audio(AudioFrame::from_planar_f32(&reorder(planes, &order), self.dec.sample_rate(), pts)));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        // Mid-stream (after a seek) nothing more is skipped.
        self.dec.set_trim_pre_skip(false);
        self.first = false;
        self.dec.reset();
    }
}
