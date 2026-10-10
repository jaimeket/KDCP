//! Pixel conversion and scaling on the CPU (the libswscale of Ketkino).
//!
//! The reference for the GPU path in `ketkino-gpu`: both must agree within one 16-bit code value
//! on test patterns (ketkino.md §9 K2).

mod convert;
mod resample;

pub use convert::{ChromaSiting, Coeffs, ConvertOptions, convert, resolve_matrix, yuv_coeffs};
pub use resample::{Filter, Taps, resize_plane, taps};
