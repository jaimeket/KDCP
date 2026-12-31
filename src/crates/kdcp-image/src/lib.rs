//! Image processing for the DCP pipeline and the Editor preview.
//!
//! The pipeline per frame is: [`crop`](Image::crop) → [`fit`] (compute a [`fit::Placement`]) →
//! [`resize`] → [`place`] into the container → [`colour`] conversion to 12-bit X'Y'Z'.
//! The preview runs the same code minus JPEG2000, so preview equals output.

mod buffer;
pub mod colour;
pub mod fit;
pub mod master;
pub mod place;
pub mod resize;

pub use buffer::{Crop, Image, Rgb16Image, RgbF32Image, Xyz12Image};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("image buffer length {len} does not match {width}×{height}×3")]
    BadBufferLength { width: u32, height: u32, len: usize },
    #[error("crop leaves no pixels ({width}×{height} image, crop {crop:?})")]
    EmptyCrop { width: u32, height: u32, crop: Crop },
    #[error("resize failed: {0}")]
    Resize(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
