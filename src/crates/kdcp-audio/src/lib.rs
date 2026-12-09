//! Audio processing for DCP sound tracks (plan §4, §7.1 Audio tab).
//!
//! Chain per content: decode (kdcp-media, f32 interleaved) → [`Resampler`] to 48 kHz (also
//! used for frame-rate speed changes) → [`ChannelMap`] to the DCP's channels, with gain →
//! [`FrameBlocker`] into one block per video frame → [`pack_24le`] for the MXF writer.

mod analysis;
mod blocker;
mod mapping;
mod resample;

pub use analysis::{Analysis, analyse};
pub use blocker::{FrameBlocker, pack_24le};
pub use mapping::{ChannelMap, DcpChannel, db_to_gain, gain_to_db, layout_name, speaker};
pub use resample::Resampler;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("audio buffer length {len} is not a multiple of {channels} channels")]
    Misaligned { len: usize, channels: usize },
    #[error("resampler: {0}")]
    Resample(String),
    #[error("loudness analysis: {0}")]
    Analysis(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// DCP sample rate used throughout v1.
pub const DCP_SAMPLE_RATE: u32 = 48_000;
