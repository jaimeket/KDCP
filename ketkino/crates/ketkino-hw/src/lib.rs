//! Hardware codecs. Today: VideoToolbox H.264 / HEVC decoding and H.264 / HEVC / ProRes encoding on
//! macOS, and surfaces (IOSurface pixel buffers) shared with the GPU. Everywhere else, and for
//! anything the hardware refuses, [`VtDecoder::new`] returns an error and the caller falls back to
//! software.

mod annexb;
pub mod audio;
#[cfg(unix)]
mod interrupt;
#[cfg(all(target_os = "macos", feature = "wgpu"))]
pub mod metal;
#[cfg(target_os = "macos")]
mod venc;
#[cfg(target_os = "macos")]
mod vt;

#[cfg(unix)]
pub use interrupt::{install_interrupt_handler, interrupted};
#[cfg(target_os = "macos")]
pub use venc::{EncodedPacket, HwRate, ParamSets, VtCodec, VtEncodeConfig, VtEncoder};
#[cfg(target_os = "macos")]
pub use vt::{SurfacePool, VtSurface};

use ketkino_core::{ColourInfo, Packet, Rational, Result, VideoFrame};

/// Codecs the hardware path handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwCodec {
    H264,
    Hevc,
}

/// What a hardware decoder needs to know about a stream.
#[derive(Clone, Debug)]
pub struct HwStream {
    pub codec: HwCodec,
    /// `avcC` / `hvcC` configuration record.
    pub extradata: Vec<u8>,
    /// The picture size the container reports (after cropping).
    pub width: u32,
    pub height: u32,
    pub time_base: Rational,
    /// Colour the container reports; VideoToolbox's own tags override unspecified fields.
    pub colour: ColourInfo,
    pub sar: Rational,
    /// Hand frames out as GPU-ready surfaces (`FrameData::Surface`) instead of copying them to
    /// CPU memory.
    pub surfaces: bool,
}

/// A VideoToolbox decoder. Frames come out in display order, in the layout VideoToolbox produced
/// (`Nv12`, `P010`, `Nv16` or `P210`): copied to CPU memory, or left in place as surfaces when
/// [`HwStream::surfaces`] is set.
pub struct VtDecoder {
    #[cfg(target_os = "macos")]
    inner: vt::Session,
}

impl VtDecoder {
    /// Opens a hardware session, or says why not (no hardware decoder, the chip can't take this
    /// profile, no parameter sets in the stream's configuration record).
    pub fn new(stream: &HwStream) -> Result<Self> {
        #[cfg(target_os = "macos")]
        {
            Ok(VtDecoder { inner: vt::Session::new(stream)? })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = stream;
            Err(ketkino_core::Error::unsupported("hardware decoding is only implemented on macOS"))
        }
    }

    /// Feeds one packet (length-prefixed NAL units, as in MP4/MKV), or `None` to drain.
    pub fn send(&mut self, packet: Option<&Packet>) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            self.inner.send(packet)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = packet;
            Ok(())
        }
    }

    pub fn receive(&mut self) -> Result<Option<VideoFrame>> {
        #[cfg(target_os = "macos")]
        {
            self.inner.receive()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(None)
        }
    }

    /// Drops pending frames and starts a fresh session (after a seek).
    pub fn flush(&mut self) {
        #[cfg(target_os = "macos")]
        self.inner.reset();
    }
}

/// Whether the machine has a hardware decoder for `codec` at all.
pub fn hardware_available(codec: HwCodec) -> bool {
    #[cfg(target_os = "macos")]
    {
        vt::hardware_available(codec)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = codec;
        false
    }
}
