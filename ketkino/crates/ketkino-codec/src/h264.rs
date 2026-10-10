use crate::{Decoder, Frame, packet_time};
use filmcraft_h264 as fc;
use ketkino_core::FrameData;
use ketkino_core::{ColourInfo, Error, Packet, PixelFormat, Plane, Planes, Rational, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

pub struct H264Decoder {
    dec: fc::Decoder,
    time_base: Rational,
    out: VecDeque<Frame>,
}

fn err(e: fc::Error) -> Error {
    match e {
        fc::Error::Unsupported(m) => Error::Unsupported(m),
        other => Error::Invalid(other.to_string()),
    }
}

impl H264Decoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let dec = if s.extradata.is_empty() { fc::Decoder::new() } else { fc::Decoder::from_avcc(&s.extradata).map_err(err)? };
        Ok(H264Decoder { dec, time_base: s.time_base, out: VecDeque::new() })
    }

    fn push(&mut self, pics: Vec<fc::Picture>) {
        for p in pics {
            let c = p.color;
            let mut colour = ColourInfo::from_h273(c.primaries as u16, c.transfer as u16, c.matrix as u16, Some(c.full_range));
            if c.primaries == 2 && c.transfer == 2 && c.matrix == 2 && !c.full_range {
                colour.range = ketkino_core::ColourRange::Unspecified;
            }
            let plane = |data: Vec<u8>, stride: usize| Plane { data, stride };
            self.out.push_back(Frame::Video(VideoFrame {
                width: p.width,
                height: p.height,
                format: PixelFormat::Yuv420p8,
                colour,
                pts: Some(Timestamp::new(p.pts, self.time_base)),
                duration: None,
                sar: if p.sar.0 > 0 && p.sar.1 > 0 { Rational::new(p.sar.0 as i64, p.sar.1 as i64) } else { Rational::new(1, 1) },
                interlaced: false,
                top_field_first: false,
                data: FrameData::Cpu(Planes(vec![plane(p.y, p.y_stride), plane(p.u, p.uv_stride), plane(p.v, p.uv_stride)])),
            }));
        }
    }
}

impl Decoder for H264Decoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        match packet {
            Some(p) => {
                let pts = packet_time(p).map_or(0, |t| t.value);
                let pics = self.dec.decode(&p.data, pts).map_err(err)?;
                self.push(pics);
            }
            None => {
                let pics = self.dec.flush();
                self.push(pics);
            }
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        let _ = self.dec.flush();
    }
}
