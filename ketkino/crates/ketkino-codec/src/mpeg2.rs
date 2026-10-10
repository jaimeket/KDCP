use crate::{Decoder, Frame, packet_time};
use filmcraft_mpeg2v as fc;
use ketkino_core::{ColourInfo, Error, FrameData, Packet, PixelFormat, Plane, Planes, Rational, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

pub struct Mpeg2Decoder {
    dec: fc::Decoder,
    time_base: Rational,
    out: VecDeque<Frame>,
    /// Elementary streams without pts: frames are numbered in display order instead.
    synthetic: Option<i64>,
    emitted: i64,
}

fn err(e: fc::Error) -> Error {
    match e {
        fc::Error::Unsupported(m) => Error::Unsupported(m),
        other => Error::Invalid(other.to_string()),
    }
}

impl Mpeg2Decoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        Ok(Mpeg2Decoder { dec: fc::Decoder::new(), time_base: s.time_base, out: VecDeque::new(), synthetic: None, emitted: 0 })
    }

    fn push(&mut self, pics: Vec<fc::Picture>) -> Result<()> {
        for p in pics {
            let format = match p.chroma {
                fc::ChromaFormat::Yuv420 => PixelFormat::Yuv420p8,
                fc::ChromaFormat::Yuv422 => PixelFormat::Yuv422p8,
                fc::ChromaFormat::Yuv444 => PixelFormat::Yuv444p8,
            };
            let cw = p.chroma_width() as usize;
            let colour = match p.info.colour {
                Some((pr, tr, mx)) => ColourInfo::from_h273(pr as u16, tr as u16, mx as u16, None),
                None => ColourInfo::default(),
            };
            let (sx, sy) = p.info.sar;
            self.out.push_back(Frame::Video(VideoFrame {
                width: p.width,
                height: p.height,
                format,
                colour,
                pts: Some(Timestamp::new(self.synthetic.map_or(p.pts, |d| self.emitted * d), self.time_base)),
                duration: None,
                sar: if sx > 0 && sy > 0 { Rational::new(sx as i64, sy as i64) } else { Rational::new(1, 1) },
                interlaced: !p.progressive_frame,
                top_field_first: p.top_field_first,
                data: FrameData::Cpu(Planes(vec![
                    Plane { data: p.y, stride: p.width as usize },
                    Plane { data: p.cb, stride: cw },
                    Plane { data: p.cr, stride: cw },
                ])),
            }));
            self.emitted += 1;
        }
        Ok(())
    }
}

impl Decoder for Mpeg2Decoder {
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
