use crate::audio_util::{reorder, vorbis_order};
use crate::{Decoder, Frame};
use ketkino_core::{AudioFrame, Error, Packet, Rational, Result, Timestamp};
use ketkino_format::StreamInfo;
use lewton::audio::PreviousWindowRight;
use lewton::header::{IdentHeader, SetupHeader};
use std::collections::VecDeque;

/// Vorbis through `lewton`. Output is numbered from zero by the samples it yields (packet times
/// don't say where a packet's output lands), and the stream's end is trimmed by the duration.
pub struct VorbisDecoder {
    ident: IdentHeader,
    setup: SetupHeader,
    window: PreviousWindowRight,
    time_base: Rational,
    next_sample: i64,
    out: VecDeque<Frame>,
}

/// Splits Xiph-laced header packets (count - 1, lengths of all but the last, packets).
fn unlace(data: &[u8]) -> Option<Vec<&[u8]>> {
    let n = *data.first()? as usize + 1;
    let mut at = 1;
    let mut lens = Vec::with_capacity(n);
    for _ in 0..n - 1 {
        let mut l = 0usize;
        loop {
            let b = *data.get(at)?;
            at += 1;
            l += b as usize;
            if b != 255 {
                break;
            }
        }
        lens.push(l);
    }
    let mut out = Vec::with_capacity(n);
    for l in lens {
        out.push(data.get(at..at + l)?);
        at += l;
    }
    out.push(data.get(at..)?);
    Some(out)
}

impl VorbisDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let h = unlace(&s.extradata).filter(|h| h.len() == 3).ok_or_else(|| Error::invalid("Vorbis stream without its three header packets"))?;
        let ident = lewton::header::read_header_ident(h[0]).map_err(|e| Error::Invalid(format!("Vorbis identification header: {e:?}")))?;
        let setup = lewton::header::read_header_setup(h[2], ident.audio_channels, (ident.blocksize_0, ident.blocksize_1))
            .map_err(|e| Error::Invalid(format!("Vorbis setup header: {e:?}")))?;
        Ok(VorbisDecoder { ident, setup, window: PreviousWindowRight::new(), time_base: s.time_base, next_sample: 0, out: VecDeque::new() })
    }
}

impl Decoder for VorbisDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let planes: Vec<Vec<f32>> = lewton::audio::read_audio_packet_generic(&self.ident, &self.setup, &p.data, &mut self.window)
            .map_err(|e| Error::Invalid(format!("Vorbis: {e:?}")))?;
        let n = planes.first().map_or(0, Vec::len);
        if n == 0 {
            return Ok(());
        }
        let order = vorbis_order(planes.len());
        let pts = Some(Timestamp::new(self.next_sample, self.time_base));
        self.next_sample += n as i64;
        self.out.push_back(Frame::Audio(AudioFrame::from_planar_f32(&reorder(planes, &order), self.ident.audio_sample_rate, pts)));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.window = PreviousWindowRight::new();
    }
}
