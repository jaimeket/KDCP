//! MXF track files for DCPs (SMPTE ST 429-3/4/6/18, ST 377-1, ST 382 sound).
//!
//! Writes and reads OP-Atom, frame-wrapped track files with the same partition layout as the
//! reference implementation (asdcplib): a closed-complete header partition padded to 16 KiB,
//! one body partition with the essence, a footer partition holding the index table, and a
//! random index pack. Encryption follows ST 429-6 (AES-128-CBC + HMAC-SHA1 MIC).
//!
//! [`ImfTrackFileWriter`] writes the track files of IMF packages instead (ST 2067-5, "AS-02");
//! [`TrackFile`] reads both.
//!
//! See `crates/kdcp-mxf/README.md` for how the layout was verified.

mod as02;
mod crypto;
pub mod iab;
mod klv;
pub mod mca;
mod metadata;
mod reader;
pub mod sync;
pub mod ul;
mod writer;

pub use as02::{ImfColour, ImfEssence, ImfSamples, ImfTrackFileWriter, ImfWriterOptions};
pub use crypto::{ContentKey, mic_key};
pub use reader::{Descriptor, MetadataSet, TrackFile};
pub use writer::{
    Essence, ImmersiveInfo, PictureInfo, SoundInfo, Summary, TimedTextInfo, TrackFileWriter,
    WriterOptions,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("invalid MXF: {0}")]
    Invalid(String),
    #[error("frame {frame} failed its integrity check (wrong key or corrupt file)")]
    Integrity { frame: u64 },
    #[error("frame {0} is out of range")]
    FrameOutOfRange(u64),
    #[error("this track file is encrypted; a content key is needed")]
    NeedsKey,
    #[error("header metadata is {0} bytes, larger than the 16 KiB header partition")]
    HeaderTooLarge(usize),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
