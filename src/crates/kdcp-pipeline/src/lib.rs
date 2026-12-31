//! The KDCP transcoder (plan §5.4): turns a [`kdcp_project::Film`] into a DCP.
//!
//! ```text
//! decode thread ─▶ bounded channel ─▶ N workers (crop → fit → place → fade → X'Y'Z' → J2K)
//!      │ (cache hits, repeats)                         │ (frame cache write)
//!      └───────────────────────────────▶ writer: reorder buffer → picture MXF per reel
//! audio: decode → speed-change resample → channel matrix × gain → mix → 24-bit → sound MXF
//! → CPL (markers, MCA config) → PKL (hashes) → ASSETMAP/VOLINDEX → sign → verify
//! ```
//!
//! - [`make_dcp`] is the entry point; [`examine`] probes content first.
//! - An IMF package takes the same path up to the conversion (`imf`): its own colour space and
//!   JPEG2000 profile, one track file per segment and virtual track, IMSC1 text.
//! - Encoded frames are cached under `<project>/cache/j2c`, keyed by everything that affects
//!   the picture ([`cache`]), so re-making after a metadata change is fast.
//! - Cancelling is cooperative ([`CancelToken`]); progress arrives as [`Progress`] events.

mod audio;
pub mod cache;
pub mod certs;
pub mod edit;
pub mod examine;
#[cfg(feature = "frontend-probe")]
mod frontend_probe;
mod imf;
mod immersive;
pub mod j2k_source;
pub mod kdm;
mod make;
pub mod merge;
pub mod preview;
mod stereo;
mod text;
mod vf;
mod video;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use imf::check_imf;
pub use make::{MadeDcp, MakeOptions, make_dcp};

/// Shared cancel flag, checked between frames.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// The error a cancelled make returns (find it with `anyhow::Error::is::<Cancelled>()`).
#[derive(Debug, thiserror::Error)]
#[error("cancelled")]
pub struct Cancelled;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Video,
    Audio,
    Hashing,
    Verifying,
}

/// A progress event: `done` of `total` units (frames, or bytes when hashing).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct Progress {
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
    /// Frames per second (video stage only).
    pub fps: Option<f64>,
}

#[cfg(test)]
mod bitrate_limits {
    /// The project's limits and the encoder's must agree.
    #[test]
    fn project_and_encoder_limits_match() {
        assert_eq!(kdcp_project::DCI_MAX_MBPS, kdcp_j2k::MAX_BITRATE_MBPS);
        assert_eq!(
            kdcp_project::HIGHER_MAX_MBPS,
            kdcp_j2k::MAX_HIGHER_BITRATE_MBPS
        );
    }
}
