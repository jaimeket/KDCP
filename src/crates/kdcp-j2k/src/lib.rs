//! JPEG2000 for DCPs: DCI cinema-profile encoding and decoding, plus a codestream inspector.
//!
//! The encoder and decoder are traits. The default encoder is our own pure-Rust
//! [`native::NativeEncoder`] (Phase 2.5: about 1.6× OpenJPEG on the M1 at the same quality);
//! OpenJPEG stays available as [`EncoderKind::OpenJpeg`] and is still the decoder. The pipeline
//! encodes many frames in parallel, which scales better than in-frame threading.

#[cfg(feature = "gpu")]
pub mod gpu;
pub mod inspect;
pub mod native;
mod openjpeg;
mod params;

pub use kdcp_image::Xyz12Image;
pub use native::master::{Chroma, Coding, MasterParams, PlanarImage, encode_master, imf_rsiz};
pub use openjpeg::OpenJpeg;
pub use params::{J2kParams, MAX_BITRATE_MBPS, MAX_HIGHER_BITRATE_MBPS, Profile, Quality};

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
    #[error("this picture can't be encoded: {0}")]
    BadImage(String),
    #[error("GPU: {0}")]
    Gpu(String),
    #[error("not a JPEG2000 codestream: {0}")]
    BadCodestream(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod kind_tests {
    use super::*;

    #[test]
    fn native_is_the_default_and_names_round_trip() {
        assert_eq!(EncoderKind::default(), EncoderKind::Native);
        for k in EncoderKind::ALL {
            assert_eq!(k.name().parse::<EncoderKind>(), Ok(k));
        }
        assert!("x".parse::<EncoderKind>().is_err());
    }
}

pub trait J2kEncoder: Send + Sync {
    /// Encodes a 12-bit X'Y'Z' frame to a raw `.j2c` codestream.
    fn encode(&self, image: &Xyz12Image, params: &J2kParams) -> Result<Vec<u8>>;
}

/// Which JPEG2000 encoder to use. [`EncoderKind::Native`] is the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EncoderKind {
    #[default]
    Native,
    OpenJpeg,
}

impl EncoderKind {
    pub const ALL: [EncoderKind; 2] = [EncoderKind::Native, EncoderKind::OpenJpeg];

    pub fn name(self) -> &'static str {
        match self {
            EncoderKind::Native => "native",
            EncoderKind::OpenJpeg => "openjpeg",
        }
    }

    /// A new encoder. Create one per encode job and share it between the worker threads: the
    /// native encoder carries rate-control hints from frame to frame.
    pub fn create(self) -> Box<dyn J2kEncoder> {
        match self {
            EncoderKind::Native => Box::new(native::NativeEncoder::new()),
            EncoderKind::OpenJpeg => Box::new(OpenJpeg),
        }
    }
}

impl std::str::FromStr for EncoderKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        EncoderKind::ALL
            .into_iter()
            .find(|k| k.name().eq_ignore_ascii_case(s))
            .ok_or_else(|| format!("unknown encoder {s:?} (native, openjpeg)"))
    }
}

/// The default encoder ([`EncoderKind::Native`]).
pub fn default_encoder() -> Box<dyn J2kEncoder> {
    EncoderKind::default().create()
}

pub trait J2kDecoder: Send + Sync {
    /// Decodes a codestream. `reduce` discards that many resolution levels (1 = half size),
    /// which the Player uses to keep up with 4K playback.
    fn decode(&self, codestream: &[u8], reduce: u8) -> Result<Xyz12Image>;
}
