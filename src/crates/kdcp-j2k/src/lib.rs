//! JPEG2000 for DCPs: DCI cinema-profile encoding and decoding, plus a codestream inspector.
//!
//! The encoder and decoder are traits so OpenJPEG can later be swapped for a faster backend
//! (plan §2.4). Encoding is single-threaded per frame on purpose: the pipeline encodes many
//! frames in parallel, which scales better than OpenJPEG's internal threading.

#[cfg(feature = "gpu")]
pub mod gpu;
pub mod inspect;
pub mod native;
mod openjpeg;
mod params;

pub use kdcp_image::Xyz12Image;
pub use openjpeg::OpenJpeg;
pub use params::{J2kParams, MAX_BITRATE_MBPS, Profile};

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum Error {
    #[error("OpenJPEG: {0}")]
    OpenJpeg(String),
    #[error("image is {width}×{height}, larger than the {profile:?} maximum")]
    TooLarge {
        width: u32,
        height: u32,
        profile: Profile,
    },
    #[error("not a JPEG2000 codestream: {0}")]
    BadCodestream(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub trait J2kEncoder: Send + Sync {
    /// Encodes a 12-bit X'Y'Z' frame to a raw `.j2c` codestream.
    fn encode(&self, image: &Xyz12Image, params: &J2kParams) -> Result<Vec<u8>>;
}

pub trait J2kDecoder: Send + Sync {
    /// Decodes a codestream. `reduce` discards that many resolution levels (1 = half size),
    /// which the Player uses to keep up with 4K playback.
    fn decode(&self, codestream: &[u8], reduce: u8) -> Result<Xyz12Image>;
}
