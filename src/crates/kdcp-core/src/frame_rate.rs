use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{Error, Rational, Result};

/// A DCP edit rate. Only the integer rates allowed in SMPTE DCPs are representable.
///
/// Source media may have any rate (see [`Rational`]); it is mapped onto one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct FrameRate(u32);

impl FrameRate {
    pub const FPS_24: FrameRate = FrameRate(24);
    pub const FPS_25: FrameRate = FrameRate(25);
    pub const FPS_30: FrameRate = FrameRate(30);
    pub const FPS_48: FrameRate = FrameRate(48);
    pub const FPS_50: FrameRate = FrameRate(50);
    pub const FPS_60: FrameRate = FrameRate(60);

    /// Every allowed DCP frame rate, ascending.
    pub const ALL: [FrameRate; 6] = [
        Self::FPS_24,
        Self::FPS_25,
        Self::FPS_30,
        Self::FPS_48,
        Self::FPS_50,
        Self::FPS_60,
    ];

    pub fn new(fps: u32) -> Result<Self> {
        let rate = FrameRate(fps);
        if Self::ALL.contains(&rate) {
            Ok(rate)
        } else {
            Err(Error::InvalidFrameRate(fps.to_string()))
        }
    }

    pub const fn fps(self) -> u32 {
        self.0
    }

    pub const fn as_rational(self) -> Rational {
        Rational::integer(self.0 as i64)
    }

    /// The DCP rate closest to a source rate (e.g. 23.976 → 24, 29.97 → 30), like
    /// DCP-o-matic's "Best" button. Ties go to the lower rate.
    pub fn best_for(source: Rational) -> FrameRate {
        let target = source.to_f64();
        Self::ALL
            .into_iter()
            .min_by(|a, b| {
                let da = (a.0 as f64 - target).abs();
                let db = (b.0 as f64 - target).abs();
                da.total_cmp(&db)
            })
            .expect("ALL is non-empty")
    }

    /// Audio samples per frame at `sample_rate` (2000 at 24 fps / 48 kHz), if it divides evenly.
    pub fn samples_per_frame(self, sample_rate: u32) -> Option<u32> {
        sample_rate
            .is_multiple_of(self.0)
            .then(|| sample_rate / self.0)
    }
}

impl TryFrom<u32> for FrameRate {
    type Error = Error;
    fn try_from(fps: u32) -> Result<Self> {
        FrameRate::new(fps)
    }
}

impl From<FrameRate> for u32 {
    fn from(r: FrameRate) -> u32 {
        r.0
    }
}

impl FromStr for FrameRate {
    type Err = Error;
    /// Accepts `24`, `24fps`, `24 fps` and `24.0`.
    fn from_str(s: &str) -> Result<Self> {
        let trimmed = s.trim().trim_end_matches("fps").trim();
        let trimmed = trimmed.strip_suffix(".0").unwrap_or(trimmed);
        trimmed
            .parse::<u32>()
            .map_err(|_| Error::InvalidFrameRate(s.to_string()))
            .and_then(FrameRate::new)
    }
}

impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_dcp_rates() {
        assert!(FrameRate::new(24).is_ok());
        assert!(FrameRate::new(23).is_err());
        assert!(FrameRate::new(0).is_err());
    }

    #[test]
    fn parses_common_spellings() {
        for s in ["24", "24fps", " 24 fps ", "24.0"] {
            assert_eq!(s.parse::<FrameRate>().unwrap(), FrameRate::FPS_24, "{s:?}");
        }
        assert!("23.976".parse::<FrameRate>().is_err());
    }

    #[test]
    fn best_rate_for_sources() {
        let r = |n, d| Rational::new(n, d).unwrap();
        assert_eq!(FrameRate::best_for(r(24000, 1001)), FrameRate::FPS_24);
        assert_eq!(FrameRate::best_for(r(30000, 1001)), FrameRate::FPS_30);
        assert_eq!(FrameRate::best_for(r(25, 1)), FrameRate::FPS_25);
        assert_eq!(FrameRate::best_for(r(60000, 1001)), FrameRate::FPS_60);
    }

    #[test]
    fn samples_per_frame() {
        assert_eq!(FrameRate::FPS_24.samples_per_frame(48_000), Some(2000));
        assert_eq!(FrameRate::FPS_25.samples_per_frame(48_000), Some(1920));
        assert_eq!(FrameRate::FPS_24.samples_per_frame(44_100), None);
    }

    #[test]
    fn serde_rejects_invalid() {
        assert_eq!(serde_json::to_string(&FrameRate::FPS_50).unwrap(), "50");
        assert!(serde_json::from_str::<FrameRate>("23").is_err());
    }
}
