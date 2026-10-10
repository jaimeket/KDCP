use crate::{Decoder, Frame, packet_time, u16_plane};
use filmcraft_dnx as fc;
use ketkino_core::{ColourInfo, Error, FrameData, Packet, PixelFormat, Planes, Rational, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

/// DNxHD/DNxHR is intra-only: frames come out in packet order.
pub struct DnxDecoder {
    time_base: Rational,
    out: VecDeque<Frame>,
}

impl DnxDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        Ok(DnxDecoder { time_base: s.time_base, out: VecDeque::new() })
    }
}

impl Decoder for DnxDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let f = fc::decode_frame(&p.data).map_err(|e| match e {
            fc::Error::UnknownCid(c) => Error::unsupported(format!("VC-3 compression ID {c}")),
            other => Error::Invalid(other.to_string()),
        })?;
        if f.rgb {
            return Err(Error::unsupported("DNxHR RGB"));
        }
        let format = match (f.chroma, f.bit_depth) {
            (fc::ChromaFormat::Yuv420, 8) => PixelFormat::Yuv420p8,
            (fc::ChromaFormat::Yuv422, 8) => PixelFormat::Yuv422p8,
            (fc::ChromaFormat::Yuv444, 8) => PixelFormat::Yuv444p8,
            (fc::ChromaFormat::Yuv420, 10) => PixelFormat::Yuv420p10,
            (fc::ChromaFormat::Yuv422, 10) => PixelFormat::Yuv422p10,
            (fc::ChromaFormat::Yuv444, 10) => PixelFormat::Yuv444p10,
            (fc::ChromaFormat::Yuv420, 12) => PixelFormat::Yuv420p12,
            (fc::ChromaFormat::Yuv422, 12) => PixelFormat::Yuv422p12,
            (fc::ChromaFormat::Yuv444, 12) => PixelFormat::Yuv444p12,
            (c, d) => return Err(Error::unsupported(format!("DNx {c:?} at {d} bits"))),
        };
        let cw = f.chroma.chroma_width(f.width) as usize;
        let colour = match f.color_volume {
            fc::ColorVolume::Bt2020Ncl | fc::ColorVolume::Bt2020Cl => ColourInfo::from_h273(9, 14, 9, Some(false)),
            _ => ColourInfo::BT709_LIMITED,
        };
        let par = if f.par.0 > 0 && f.par.1 > 0 { Rational::new(f.par.0 as i64, f.par.1 as i64) } else { Rational::new(1, 1) };
        let depth = f.bit_depth;
        self.out.push_back(Frame::Video(VideoFrame {
            width: f.width,
            height: f.height,
            format,
            colour,
            pts: packet_time(p).map(|t| Timestamp::new(t.value, self.time_base)),
            duration: p.duration,
            sar: par,
            interlaced: f.interlace != fc::Interlace::Progressive,
            top_field_first: f.interlace == fc::Interlace::TopFieldFirst,
            data: FrameData::Cpu(Planes(vec![u16_plane(&f.y, f.width as usize, depth), u16_plane(&f.cb, cw, depth), u16_plane(&f.cr, cw, depth)])),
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
