//! Codecs: the libavcodec of Ketkino.
//!
//! [`open_decoder`] picks a decoder for a stream. Hardware decoders will be tried first once
//! `ketkino-hw` exists (K2); today everything is software.

mod aac;
mod ac3;
mod audio_util;
mod av1;
mod dnx;
mod h264;
mod hevc;
mod mpeg2;
mod opus;
mod pcm;
mod prores;
mod reader;
mod vp9;

use ketkino_core::{AudioFrame, CodecId, Error, Packet, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;

pub use reader::StreamReader;

#[derive(Clone, Debug)]
pub enum Frame {
    Video(VideoFrame),
    Audio(AudioFrame),
}

/// FFmpeg's send/receive model: it handles B-frame reordering and draining the same way for every
/// codec.
pub trait Decoder: Send {
    /// Feeds one packet; `None` signals the end of the stream and drains the decoder.
    fn send(&mut self, packet: Option<&Packet>) -> Result<()>;

    /// The next frame in display order, or `None` when the decoder needs more input (or, after
    /// draining, has finished).
    fn receive(&mut self) -> Result<Option<Frame>>;

    /// Drops pending frames and decoding state. Call after a seek.
    fn flush(&mut self);
}

/// Opens a software decoder for `stream`.
pub fn open_decoder(stream: &StreamInfo) -> Result<Box<dyn Decoder>> {
    match &stream.codec {
        CodecId::H264 => Ok(Box::new(h264::H264Decoder::new(stream)?)),
        CodecId::Hevc => Ok(Box::new(hevc::HevcDecoder::new(stream)?)),
        CodecId::ProRes => Ok(Box::new(prores::ProResDecoder::new(stream)?)),
        CodecId::Dnxhd => Ok(Box::new(dnx::DnxDecoder::new(stream)?)),
        CodecId::Mpeg2Video | CodecId::Mpeg1Video => Ok(Box::new(mpeg2::Mpeg2Decoder::new(stream)?)),
        CodecId::Aac => Ok(Box::new(aac::AacDecoder::new(stream)?)),
        CodecId::Opus => Ok(Box::new(opus::OpusDecoder::new(stream)?)),
        CodecId::Ac3 => Ok(Box::new(ac3::Ac3Decoder::new(stream)?)),
        CodecId::Vp9 => Ok(Box::new(vp9::Vp9Decoder::new(stream)?)),
        CodecId::Av1 => Ok(Box::new(av1::Av1Decoder::new(stream)?)),
        CodecId::Pcm { .. } => Ok(Box::new(pcm::PcmDecoder::new(stream)?)),
        other => Err(Error::unsupported(format!("no decoder for {}", other.name()))),
    }
}

/// Samples held as `u16` to Ketkino's byte layout: 8-bit as bytes, deeper as 16-bit little endian.
pub(crate) fn u16_plane(samples: &[u16], width: usize, depth: u8) -> ketkino_core::Plane {
    if depth <= 8 {
        ketkino_core::Plane { data: samples.iter().map(|&s| s as u8).collect(), stride: width }
    } else {
        ketkino_core::Plane { data: samples.iter().flat_map(|s| s.to_le_bytes()).collect(), stride: width * 2 }
    }
}

/// The planar YUV format for a chroma subsampling and bit depth.
pub(crate) fn yuv_format(ssx: u8, ssy: u8, depth: u8) -> Result<ketkino_core::PixelFormat> {
    use ketkino_core::PixelFormat::*;
    Ok(match (ssx, ssy, depth) {
        (1, 1, 8) => Yuv420p8,
        (1, 0, 8) => Yuv422p8,
        (0, 0, 8) => Yuv444p8,
        (1, 1, 10) => Yuv420p10,
        (1, 0, 10) => Yuv422p10,
        (0, 0, 10) => Yuv444p10,
        (1, 1, 12) => Yuv420p12,
        (1, 0, 12) => Yuv422p12,
        (0, 0, 12) => Yuv444p12,
        _ => return Err(Error::unsupported(format!("YUV subsampling {ssx}{ssy} at {depth} bits"))),
    })
}

/// A packet's presentation time, falling back to its decode time.
pub(crate) fn packet_time(p: &Packet) -> Option<Timestamp> {
    p.pts.or(p.dts)
}
