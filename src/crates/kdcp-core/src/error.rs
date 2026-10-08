use thiserror::Error;

/// Errors from `kdcp-core` parsing and validation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum Error {
    #[error("rational denominator must not be zero")]
    ZeroDenominator,
    #[error("{0} fps is not a valid DCP frame rate (allowed: 24, 25, 30, 48, 50, 60)")]
    InvalidFrameRate(String),
    #[error("invalid timecode {0:?} (expected HH:MM:SS:FF)")]
    InvalidTimecode(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
