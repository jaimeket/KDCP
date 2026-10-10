use crate::{Decoder, Frame, packet_time, yuv_format};
use filmcraft_vp9 as fc;
use ketkino_core::{ColourInfo, Error, FrameData, Packet, Plane, Planes, Rational, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

pub struct Vp9Decoder {
    dec: fc::Decoder,
    time_base: Rational,
    out: VecDeque<Frame>,
}

fn err(e: fc::Error) -> Error {
    Error::Invalid(e.to_string())
}

impl Vp9Decoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        Ok(Vp9Decoder { dec: fc::Decoder::new(), time_base: s.time_base, out: VecDeque::new() })
    }

    fn push(&mut self, pics: Vec<fc::Picture>) -> Result<()> {
        for p in pics {
            let format = yuv_format(p.subsampling_x as u8, p.subsampling_y as u8, p.bit_depth as u8)?;
            let bytes = format.bytes_per_sample();
            let plane = |pl: &fc::Plane, stride: usize| Plane { data: pl.to_le_bytes(), stride: stride * bytes };
            // Matrix and primaries follow the VP9 colour_space code.
            let (pr, tr, mx) = match p.color.color_space {
                1 | 3 => (6, 6, 6),
                2 => (1, 1, 1),
                5 => (9, 14, 9),
                7 => (1, 13, 0),
                _ => (2, 2, 2),
            };
            let colour = ColourInfo::from_h273(pr, tr, mx, Some(p.color.full_range));
            self.out.push_back(Frame::Video(VideoFrame {
                width: p.width,
                height: p.height,
                format,
                colour,
                pts: Some(Timestamp::new(p.pts, self.time_base)),
                duration: None,
                sar: Rational::new(1, 1),
                interlaced: false,
                top_field_first: false,
                data: FrameData::Cpu(Planes(vec![plane(&p.y, p.y_stride), plane(&p.u, p.uv_stride), plane(&p.v, p.uv_stride)])),
            }));
        }
        Ok(())
    }
}

impl Decoder for Vp9Decoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let pics = match packet {
            Some(p) => self.dec.decode(&p.data, packet_time(p).map_or(0, |t| t.value)).map_err(err)?,
            None => self.dec.flush(),
        };
        self.push(pics)
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.dec.reset();
    }
}
