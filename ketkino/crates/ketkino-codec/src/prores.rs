use crate::{Decoder, Frame, packet_time, u16_plane};
use filmcraft_prores as fc;
use ketkino_core::{ColourInfo, Error, FrameData, Packet, PixelFormat, Planes, Rational, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

/// ProRes is intra-only, so frames come out in packet order with no delay.
pub struct ProResDecoder {
    time_base: Rational,
    out: VecDeque<Frame>,
}

impl ProResDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        Ok(ProResDecoder { time_base: s.time_base, out: VecDeque::new() })
    }
}

impl Decoder for ProResDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let f = fc::decode_frame(&p.data).map_err(|e| match e {
            fc::Error::Unsupported(m) => Error::unsupported(m),
            other => Error::Invalid(other.to_string()),
        })?;
        let format = match (f.chroma, f.bit_depth) {
            (fc::ChromaFormat::Yuv422, 10) => PixelFormat::Yuv422p10,
            (fc::ChromaFormat::Yuv422, 12) => PixelFormat::Yuv422p12,
            (fc::ChromaFormat::Yuv444, 10) => PixelFormat::Yuv444p10,
            (fc::ChromaFormat::Yuv444, 12) if f.alpha.is_some() => PixelFormat::Yuva444p12,
            (fc::ChromaFormat::Yuv444, 12) => PixelFormat::Yuv444p12,
            (c, d) => return Err(Error::unsupported(format!("ProRes {c:?} at {d} bits"))),
        };
        let cw = f.chroma.chroma_width(f.width) as usize;
        let colour = ColourInfo::from_h273(f.color.primaries as u16, f.color.transfer as u16, f.color.matrix as u16, Some(false));
        self.out.push_back(Frame::Video(VideoFrame {
            width: f.width,
            height: f.height,
            format,
            colour,
            pts: packet_time(p).map(|t| Timestamp::new(t.value, self.time_base)),
            duration: p.duration,
            sar: Rational::new(1, 1),
            interlaced: f.interlace != fc::Interlace::Progressive,
            top_field_first: f.interlace == fc::Interlace::TopFieldFirst,
            data: FrameData::Cpu(Planes({
                let mut planes = vec![u16_plane(&f.y, f.width as usize, f.bit_depth), u16_plane(&f.cb, cw, f.bit_depth), u16_plane(&f.cr, cw, f.bit_depth)];
                if format == PixelFormat::Yuva444p12
                    && let Some(a) = &f.alpha
                {
                    planes.push(u16_plane(a, f.width as usize, f.bit_depth));
                }
                planes
            })),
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
