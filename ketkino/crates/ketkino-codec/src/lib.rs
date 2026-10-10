//! Codecs: the libavcodec of Ketkino.
//!
//! [`open_decoder`] picks a decoder for a stream. Hardware decoders will be tried first once
//! `ketkino-hw` exists (K2); today everything is software.

mod h264;
mod hevc;
mod pcm;
mod prores;

use ketkino_core::{AudioFrame, CodecId, Error, Packet, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;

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
        CodecId::Pcm { .. } => Ok(Box::new(pcm::PcmDecoder::new(stream)?)),
        other => Err(Error::unsupported(format!("no decoder for {}", other.name()))),
    }
}

/// A packet's presentation time, falling back to its decode time.
pub(crate) fn packet_time(p: &Packet) -> Option<Timestamp> {
    p.pts.or(p.dts)
}
