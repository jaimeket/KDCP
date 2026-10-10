use crate::{Decoder, Frame, packet_time, u16_plane, yuv_format};
use filmcraft_av1 as fc;
use ketkino_core::{ColourInfo, Error, FrameData, Packet, Planes, Rational, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

pub struct Av1Decoder {
    dec: fc::Decoder,
    time_base: Rational,
    out: VecDeque<Frame>,
}

fn err(e: fc::Error) -> Error {
    Error::Invalid(e.to_string())
}

impl Av1Decoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let mut dec = fc::Decoder::new();
        // `av1C`: 4 bytes of configuration, then config OBUs (normally the sequence header).
        if s.extradata.len() > 4 {
            let _ = dec.decode(&s.extradata[4..]);
        }
        Ok(Av1Decoder { dec, time_base: s.time_base, out: VecDeque::new() })
    }

    fn push(&mut self, pics: Vec<fc::Picture>) -> Result<()> {
        for p in pics {
            if p.mono_chrome {
                return Err(Error::unsupported("monochrome AV1"));
            }
            let format = yuv_format(p.subsampling_x, p.subsampling_y, p.bit_depth)?;
            let colour = ColourInfo::from_h273(p.color_primaries as u16, p.transfer_characteristics as u16, p.matrix_coefficients as u16, Some(p.full_range));
            let plane = |i: usize| u16_plane(&p.planes[i], p.plane_width(i) as usize, p.bit_depth);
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
                data: FrameData::Cpu(Planes(vec![plane(0), plane(1), plane(2)])),
            }));
        }
        Ok(())
    }
}

impl Decoder for Av1Decoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let pics = match packet {
            Some(p) => self.dec.decode_pts(&p.data, packet_time(p).map_or(0, |t| t.value)).map_err(err)?,
            None => self.dec.flush_result().map_err(err)?,
        };
        self.push(pics)
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
        let _ = self.dec.flush();
    }
}
