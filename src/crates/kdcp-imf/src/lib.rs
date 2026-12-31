//! IMF packages (Interoperable Master Format, SMPTE ST 2067), Application 2E.
//!
//! - [`Cpl`] is the composition playlist (ST 2067-3): segments, one sequence per virtual track,
//!   resources that point into track files.
//! - [`regxml`] turns the essence descriptor of a finished track file into the XML that the CPL
//!   carries (ST 2001-1), so the two always agree.
//! - [`write_package`] writes the CPL, an output profile list, the packing list and the asset
//!   map around finished track files. A supplemental package lists only its own files; its CPL
//!   also refers to those of the original.
//! - [`Imp`] reads a package back, and [`Imp::check`] looks for problems.
//!
//! The track files themselves come from [`kdcp_mxf::ImfTrackFileWriter`]. Netflix Photon is the
//! outside check (`kdcp-testkit`, `tests/imf.rs`).

mod cpl;
mod package;
mod reader;
pub mod regxml;

use std::path::PathBuf;

pub use cpl::{Cpl, EssenceDescriptor, Marker, Resource, Segment, Sequence, SequenceKind};
pub use package::{PackageOptions, WrittenPackage, write_package};
pub use reader::{Imp, is_imf};

/// Application 2E, 2016 edition.
pub const APP_2E: &str = "http://www.smpte-ra.org/schemas/2067-21/2016";
/// Application 2E, 2020 edition: the first to allow BT.709 pictures of more than 10 bits.
pub const APP_2E_2020: &str = "http://www.smpte-ra.org/ns/2067-21/2020";

/// The oldest edition of Application 2E that a picture track file meets, which the most players
/// know.
pub fn application(colour: kdcp_mxf::ImfColour, depth: u8) -> &'static str {
    if colour == kdcp_mxf::ImfColour::Bt709 && depth > 10 {
        APP_2E_2020
    } else {
        APP_2E
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("{0}: {1}")]
    Xml(PathBuf, String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Mxf(#[from] kdcp_mxf::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
