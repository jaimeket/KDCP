use crate::{Decoder, Frame, packet_time};
use filmcraft_hevc as fc;
use ketkino_core::{ColourInfo, Error, FrameData, Packet, PixelFormat, Plane, Planes, Rational, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

pub struct HevcDecoder {
    dec: fc::Decoder,
    time_base: Rational,
    out: VecDeque<Frame>,
    /// Raw elementary streams have no pts: frames are numbered in display order instead.
    synthetic: Option<i64>,
    emitted: i64,
}

fn err(e: fc::Error) -> Error {
    match e {
        fc::Error::Unsupported(m) => Error::Unsupported(m),
        other => Error::Invalid(other.to_string()),
    }
}

impl HevcDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let dec = if s.extradata.is_empty() { fc::Decoder::new() } else { fc::Decoder::from_hvcc(&s.extradata).map_err(err)? };
        Ok(HevcDecoder { dec, time_base: s.time_base, out: VecDeque::new(), synthetic: None, emitted: 0 })
    }

    fn push(&mut self, pics: Vec<fc::Picture>) -> Result<()> {
        for p in pics {
            let format = match p.bit_depth {
                8 => PixelFormat::Yuv420p8,
                10 => PixelFormat::Yuv420p10,
                12 => PixelFormat::Yuv420p12,
                n => return Err(Error::unsupported(format!("{n}-bit HEVC"))),
            };
            let c = p.color;
            let colour = ColourInfo::from_vui(c.primaries as u16, c.transfer as u16, c.matrix as u16, c.full_range);
            // Keep the sample layout in bytes: 8-bit as is, deeper as 16-bit little endian.
            let plane = |pl: &fc::Plane, stride_samples: usize| Plane { data: pl.to_le_bytes(), stride: stride_samples * format.bytes_per_sample() };
            self.out.push_back(Frame::Video(VideoFrame {
                width: p.width,
                height: p.height,
                format,
                colour,
                pts: Some(Timestamp::new(self.synthetic.map_or(p.pts, |d| self.emitted * d), self.time_base)),
                duration: None,
                sar: if p.sar.0 > 0 && p.sar.1 > 0 { Rational::new(p.sar.0 as i64, p.sar.1 as i64) } else { Rational::new(1, 1) },
                interlaced: false,
                top_field_first: false,
                data: FrameData::Cpu(Planes(vec![plane(&p.y, p.y_stride), plane(&p.u, p.uv_stride), plane(&p.v, p.uv_stride)])),
            }));
            self.emitted += 1;
        }
        Ok(())
    }
}

impl Decoder for HevcDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let pics = match packet {
            Some(p) => {
                if self.synthetic.is_none() && p.pts.is_none() && p.dts.is_some() {
                    self.synthetic = Some(p.duration.map_or(1, |d| d.value.max(1)));
                }
                self.dec.decode(&p.data, packet_time(p).map_or(0, |t| t.value)).map_err(err)?
            }
            None => self.dec.flush(),
        };
        self.push(pics)
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        self.emitted = 0;
        let _ = self.dec.flush();
    }
}
