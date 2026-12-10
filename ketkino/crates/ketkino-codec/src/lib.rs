//! Codecs: the libavcodec of Ketkino.
//!
//! [`open_decoder`] picks a decoder for a stream. Hardware decoders will be tried first once
//! `ketkino-hw` exists (K2); today everything is software.

mod aac;
mod ac3;
mod at_audio;
mod audio_util;
mod av1;
mod dnx;
mod encode;
mod flac;
mod h264;
mod hevc;
mod hw;
mod image;
mod media_reader;
mod mp3;
mod mpeg2;
mod opus;
mod pcm;
mod prores;
mod reader;
mod vorbis;
mod vp9;

use ketkino_core::{AudioFrame, CodecId, Error, Packet, Result, Timestamp, VideoFrame};
use ketkino_format::StreamInfo;

pub use encode::{
    AacEncoder, AudioSpec, DnxEncoder, Encoder, EncoderSettings, H264Encoder, ImageEncoder, InputFormat, PcmEncoder, ProResEncoder, RateControl, StreamSpec,
    VideoSpec, convert_samples, open_encoder, uses_videotoolbox,
};
pub use media_reader::MediaReader;
pub use reader::StreamReader;

#[derive(Clone, Debug)]
pub enum Frame {
    Video(VideoFrame),
    Audio(AudioFrame),
}

/// FFmpeg's send/receive model: it handles B-frame reordering and draining the same way for every
/// codec.
pub trait Decoder: Send {
    /// Which implementation is running ("software", "VideoToolbox"), for logs and the CLI.
    fn name(&self) -> &'static str {
        "software"
    }

    /// Feeds one packet; `None` signals the end of the stream and drains the decoder.
    fn send(&mut self, packet: Option<&Packet>) -> Result<()>;

    /// The next frame in display order, or `None` when the decoder needs more input (or, after
    /// draining, has finished).
    fn receive(&mut self) -> Result<Option<Frame>>;

    /// Drops pending frames and decoding state. Call after a seek.
    fn flush(&mut self);

    /// Audio sample frames (per channel) this decoder has put out as silence because it couldn't
    /// decode them (corrupt data), since it was created. Callers warn when this is large.
    fn concealed_samples(&self) -> u64 {
        0
    }
}

/// Whether to use the hardware decoder when there is one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HwPolicy {
    /// Hardware where the chip takes the stream, software otherwise. `KETKINO_HW=0` forces software.
    #[default]
    Auto,
    /// Software only.
    Off,
    /// Hardware only: an error if it can't be used.
    Required,
}

/// Opens a decoder for `stream`: hardware first where it applies, else software (see [`HwPolicy`]).
pub fn open_decoder(stream: &StreamInfo) -> Result<Box<dyn Decoder>> {
    open_decoder_with(stream, HwPolicy::Auto)
}

pub fn open_decoder_with(stream: &StreamInfo, policy: HwPolicy) -> Result<Box<dyn Decoder>> {
    open_decoder_opts(stream, DecoderOptions { hw: policy, gpu_surfaces: false })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecoderOptions {
    pub hw: HwPolicy,
    /// Hardware decoders hand out GPU surfaces (`FrameData::Surface`) instead of CPU copies, for
    /// callers that convert on the GPU. Software decoders always produce CPU frames.
    pub gpu_surfaces: bool,
}

pub fn open_decoder_opts(stream: &StreamInfo, opts: DecoderOptions) -> Result<Box<dyn Decoder>> {
    let policy = opts.hw;
    // The platform's audio decoders (AudioToolbox) are not "hardware": they are the decoder for
    // those formats on that platform, whatever the policy.
    if at_audio::applies(stream) {
        return Ok(Box::new(Guarded(Box::new(at_audio::AtAacDecoder::new(stream)?))));
    }
    let env_off = std::env::var("KETKINO_HW").is_ok_and(|v| v.trim() == "0");
    if policy != HwPolicy::Off && !(env_off && policy == HwPolicy::Auto) && hw::hw_stream(stream).is_some() {
        match hw::HwDecoder::open(stream, opts.gpu_surfaces) {
            Ok(d) => return Ok(Box::new(d)),
            Err(e) if policy == HwPolicy::Required => return Err(e),
            Err(e) => log::info!("no hardware decoder for {} ({e}); using software", stream.codec.name()),
        }
    } else if policy == HwPolicy::Required {
        return Err(Error::unsupported("hardware decoding isn't available for this stream"));
    }
    open_software(stream)
}

/// A decoder whose panics (bugs triggered by damaged streams) become errors.
struct Guarded(Box<dyn Decoder>);

impl Decoder for Guarded {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        ketkino_core::guard("decoder", || self.0.send(packet))
    }
    fn receive(&mut self) -> Result<Option<Frame>> {
        ketkino_core::guard("decoder", || self.0.receive())
    }
    fn flush(&mut self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.0.flush()));
    }
}

pub(crate) fn open_software(stream: &StreamInfo) -> Result<Box<dyn Decoder>> {
    let d = ketkino_core::guard("decoder", || open_software_unguarded(stream))?;
    Ok(Box::new(Guarded(d)))
}

fn open_software_unguarded(stream: &StreamInfo) -> Result<Box<dyn Decoder>> {
    match &stream.codec {
        CodecId::H264 => Ok(Box::new(h264::H264Decoder::new(stream)?)),
        CodecId::Hevc => Ok(Box::new(hevc::HevcDecoder::new(stream)?)),
        CodecId::ProRes => Ok(Box::new(prores::ProResDecoder::new(stream)?)),
        CodecId::Dnxhd => Ok(Box::new(dnx::DnxDecoder::new(stream)?)),
        CodecId::Mpeg2Video | CodecId::Mpeg1Video => Ok(Box::new(mpeg2::Mpeg2Decoder::new(stream)?)),
        CodecId::Flac => Ok(Box::new(flac::FlacDecoder::new(stream)?)),
        CodecId::Mp3 => Ok(Box::new(mp3::Mp3Decoder::new(stream)?)),
        CodecId::Png | CodecId::Tiff | CodecId::Dpx | CodecId::Mjpeg => Ok(Box::new(image::ImageDecoder::new(stream)?)),
        CodecId::Vorbis => Ok(Box::new(vorbis::VorbisDecoder::new(stream)?)),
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
