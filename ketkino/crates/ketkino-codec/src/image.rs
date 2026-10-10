//! Still-image decoders: PNG, TIFF and JPEG through the `image` crate (JPEG covers Motion JPEG
//! frames too), and DPX written from SMPTE 268M. Output is full-range RGB (or grey).

use crate::{Decoder, Frame, packet_time};
use ketkino_core::{
    CodecId, ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, Error, FrameData, Packet, PixelFormat, Plane, Planes, Rational, Result, Timestamp,
    TransferFunction, VideoFrame,
};
use ketkino_format::StreamInfo;
use std::collections::VecDeque;

pub struct ImageDecoder {
    codec: CodecId,
    time_base: Rational,
    out: VecDeque<Frame>,
}

impl ImageDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        Ok(ImageDecoder { codec: s.codec.clone(), time_base: s.time_base, out: VecDeque::new() })
    }
}

fn rgb_colour(transfer: TransferFunction) -> ColourInfo {
    ColourInfo { primaries: ColourPrimaries::Bt709, transfer, matrix: ColourMatrix::Identity, range: ColourRange::Full, mastering: None, max_cll: None }
}

fn frame(width: u32, height: u32, format: PixelFormat, data: Vec<u8>, colour: ColourInfo) -> VideoFrame {
    let stride = data.len() / height.max(1) as usize;
    VideoFrame {
        width,
        height,
        format,
        colour,
        pts: None,
        duration: None,
        sar: Rational::new(1, 1),
        interlaced: false,
        top_field_first: false,
        data: FrameData::Cpu(Planes(vec![Plane { data, stride }])),
    }
}

fn from_dynamic(img: image::DynamicImage) -> Result<VideoFrame> {
    use image::DynamicImage as D;
    let (w, h) = (img.width(), img.height());
    let srgb = rgb_colour(TransferFunction::Srgb);
    let le16 = |v: Vec<u16>| v.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
    Ok(match img {
        D::ImageLuma8(i) => frame(w, h, PixelFormat::Gray8, i.into_raw(), srgb),
        D::ImageLuma16(i) => frame(w, h, PixelFormat::Gray16, le16(i.into_raw()), srgb),
        D::ImageRgb8(i) => frame(w, h, PixelFormat::Rgb8, i.into_raw(), srgb),
        D::ImageRgba8(i) => frame(w, h, PixelFormat::Rgba8, i.into_raw(), srgb),
        D::ImageLumaA8(i) => frame(w, h, PixelFormat::Rgba8, D::ImageLumaA8(i).into_rgba8().into_raw(), srgb),
        D::ImageRgb16(i) => frame(w, h, PixelFormat::Rgb48, le16(i.into_raw()), srgb),
        D::ImageRgba16(i) => frame(w, h, PixelFormat::Rgba64, le16(i.into_raw()), srgb),
        D::ImageLumaA16(i) => frame(w, h, PixelFormat::Rgba64, le16(D::ImageLumaA16(i).into_rgba16().into_raw()), srgb),
        other => frame(w, h, PixelFormat::Rgba64, le16(other.into_rgba16().into_raw()), srgb),
    })
}

impl Decoder for ImageDecoder {
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        let Some(p) = packet else { return Ok(()) };
        let mut f = match self.codec {
            CodecId::Dpx => decode_dpx(&p.data)?,
            _ => {
                let fmt = match self.codec {
                    CodecId::Png => image::ImageFormat::Png,
                    CodecId::Tiff => image::ImageFormat::Tiff,
                    _ => image::ImageFormat::Jpeg,
                };
                from_dynamic(image::load_from_memory_with_format(&p.data, fmt).map_err(|e| Error::Invalid(format!("image: {e}")))?)?
            }
        };
        f.pts = packet_time(p).map(|t| Timestamp::new(t.value, self.time_base));
        f.duration = p.duration;
        self.out.push_back(Frame::Video(f));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>> {
        Ok(self.out.pop_front())
    }

    fn flush(&mut self) {
        self.out.clear();
    }
}

/// DPX, RGB / RGBA / luma at 8, 10, 12 or 16 bits, packed or padded (method A or B). Cineon-style
/// log transfer functions aren't applied: samples come out as stored.
pub fn decode_dpx(d: &[u8]) -> Result<VideoFrame> {
    if d.len() < 812 {
        return Err(Error::invalid("DPX file too short"));
    }
    let le = &d[..4] == b"XPDS";
    let u32_at = |o: usize| {
        let b = [d[o], d[o + 1], d[o + 2], d[o + 3]];
        if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
    };
    let u16_at = |o: usize| if le { u16::from_le_bytes([d[o], d[o + 1]]) } else { u16::from_be_bytes([d[o], d[o + 1]]) };
    let (w, h) = (u32_at(772) as usize, u32_at(776) as usize);
    if w == 0 || h == 0 || w > 1 << 16 || h > 1 << 16 {
        return Err(Error::invalid("DPX with an impossible size"));
    }
    let (descriptor, bits, packing) = (d[800], d[803] as usize, u16_at(804));
    let data_offset = u32_at(808).max(u32_at(4)) as usize;
    let channels = match descriptor {
        50 => 3,
        51 | 52 => 4,
        6 => 1,
        other => return Err(Error::unsupported(format!("DPX descriptor {other}"))),
    };
    if !matches!(bits, 8 | 10 | 12 | 16) {
        return Err(Error::unsupported(format!("DPX at {bits} bits")));
    }
    let data = d.get(data_offset..).ok_or_else(|| Error::invalid("DPX data offset is past the end"))?;
    // Samples as u16 codes, row by row.
    let mut samples = vec![0u16; w * h * channels];
    let word = |i: usize| -> Option<u32> {
        let b = data.get(i * 4..i * 4 + 4)?;
        Some(if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) })
    };
    match (bits, packing) {
        (8, _) => {
            let src = data.get(..samples.len()).ok_or_else(|| Error::invalid("DPX data is truncated"))?;
            samples.iter_mut().zip(src).for_each(|(o, &b)| *o = b as u16);
        }
        (16, _) | (12, 1 | 2) => {
            let src = data.get(..samples.len() * 2).ok_or_else(|| Error::invalid("DPX data is truncated"))?;
            for (o, b) in samples.iter_mut().zip(src.as_chunks::<2>().0) {
                let v = if le { u16::from_le_bytes(*b) } else { u16::from_be_bytes(*b) };
                // 12-bit words hold the code in the high bits (method A) or low bits (method B).
                *o = match (bits, packing) {
                    (12, 1) => v >> 4,
                    _ => v,
                };
            }
        }
        (10, 1 | 2) => {
            // Three 10-bit samples per 32-bit word, rows start on a word boundary.
            let row_words = (w * channels).div_ceil(3);
            for y in 0..h {
                for i in 0..w * channels {
                    let wd = word(y * row_words + i / 3).ok_or_else(|| Error::invalid("DPX data is truncated"))?;
                    let shift = match packing {
                        1 => 22 - 10 * (i % 3) as u32,
                        _ => 20 - 10 * (i % 3) as u32,
                    };
                    samples[y * w * channels + i] = ((wd >> shift) & 0x3FF) as u16;
                }
            }
        }
        (b, p) => return Err(Error::unsupported(format!("DPX {b}-bit samples with packing {p}"))),
    }
    // ABGR is stored reversed.
    if descriptor == 52 {
        for px in samples.as_chunks_mut::<4>().0 {
            px.reverse();
        }
    }
    let format = match (bits == 8, channels) {
        (true, 1) => PixelFormat::Gray8,
        (true, 3) => PixelFormat::Rgb8,
        (true, _) => PixelFormat::Rgba8,
        (false, 1) => PixelFormat::Gray16,
        (false, 3) => PixelFormat::Rgb48,
        (false, _) => PixelFormat::Rgba64,
    };
    let out: Vec<u8> = if bits == 8 {
        samples.iter().map(|&v| v as u8).collect()
    } else {
        // Expand to 16 bits by bit replication, so full scale stays full scale.
        let b = bits as u32;
        samples.iter().flat_map(|&v| if b == 16 { v } else { (v << (16 - b)) | (v >> (2 * b - 16)) }.to_le_bytes()).collect()
    };
    let transfer = TransferFunction::Unspecified;
    Ok(frame(w as u32, h as u32, format, out, rgb_colour(transfer)))
}
