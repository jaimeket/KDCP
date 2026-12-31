//! The DCP layer: composition playlists, packing lists, asset maps, naming, reading and
//! verification (SMPTE ST 429-7/8/9, ST 429-16 / RDD 52 Bv2.1, ISDCF naming).

pub mod cpl;
mod hash;
pub mod naming;
mod package;
pub mod pkl;
pub mod reader;
pub mod verify;
pub mod xml;

use std::path::PathBuf;

pub use hash::{hash_bytes, hash_file};
pub use package::{PackageOptions, PackageResult, TrackFileEntry, write_package};

/// DCP flavour. SMPTE is the default and the only one written in v1 so far; Interop is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Standard {
    Smpte,
    Interop,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("{0}: invalid XML: {1}")]
    Xml(PathBuf, String),
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Crypto(#[from] kdcp_crypto::Error),
    #[error(transparent)]
    Mxf(#[from] kdcp_mxf::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
