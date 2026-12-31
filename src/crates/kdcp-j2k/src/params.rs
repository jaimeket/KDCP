use kdcp_core::FrameRate;

/// DCI JPEG2000 profile (ISO/IEC 15444-1 Amd 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Profile {
    /// Up to 2048×1080, Rsiz = 3.
    Cinema2K,
    /// Up to 4096×2160, Rsiz = 4.
    Cinema4K,
}

impl Profile {
    pub const fn rsiz(self) -> u16 {
        match self {
            Profile::Cinema2K => 3,
            Profile::Cinema4K => 4,
        }
    }

    pub const fn max_size(self) -> (u32, u32) {
        match self {
            Profile::Cinema2K => (2048, 1080),
            Profile::Cinema4K => (4096, 2160),
        }
    }

    /// Wavelet decomposition levels: 5 for 2K, 6 for 4K (one extra level holds the 4K detail).
    pub const fn decomposition_levels(self) -> u8 {
        match self {
            Profile::Cinema2K => 5,
            Profile::Cinema4K => 6,
        }
    }
}

/// Everything that controls a frame's encoding. Part of the encode-cache key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct J2kParams {
    pub profile: Profile,
    /// Target bit rate in Mbit/s (DCP-o-matic's "JPEG2000 bandwidth"). Capped at 250, or at 500
    /// with [`J2kParams::allow_higher_bitrate`].
    pub bitrate_mbps: u32,
    pub frame_rate: FrameRate,
    /// Opt in to bit rates above the DCI limit (up to [`MAX_HIGHER_BITRATE_MBPS`]). The result
    /// is not DCI-compliant: the DCI frame and component limits no longer apply.
    pub allow_higher_bitrate: bool,
    /// How much of the bit budget to use. See [`Quality`].
    pub quality: Quality,
    /// Visual weighting for an audience this many picture heights from the screen: errors the
    /// eye can't see from there count for less. `None`: plain squared error. Native encoder only.
    pub viewing_distance: Option<f64>,
}

/// How the native encoder spends the bit budget (`bitrate_mbps` is always the ceiling).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Quality {
    /// Constant quality: stop coding once extra bytes no longer improve the picture by more
    /// than the target. Easy frames use few bytes, so files are much smaller and encoding is
    /// faster. Calibrated against easyDCP's output size on real footage.
    Standard,
    /// Constant quality at a finer target than `Standard`.
    High,
    /// Fill the whole bit budget (the behaviour before this setting existed).
    #[default]
    Maximum,
}

impl Quality {
    /// The rate-control threshold λ (distortion per byte, in the encoder's units) below which
    /// no pass is kept; `None` for [`Quality::Maximum`]. `KDCP_J2K_QUALITY_LAMBDA` overrides it
    /// for calibration.
    pub fn lambda_floor(self, profile: Profile) -> Option<f64> {
        let base = match (self, profile) {
            (Quality::Maximum, _) => return None,
            (Quality::Standard, Profile::Cinema2K) => STANDARD_LAMBDA_2K,
            (Quality::Standard, Profile::Cinema4K) => STANDARD_LAMBDA_4K,
            (Quality::High, Profile::Cinema2K) => HIGH_LAMBDA_2K,
            (Quality::High, Profile::Cinema4K) => HIGH_LAMBDA_4K,
        };
        static OVERRIDE: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
        let o = *OVERRIDE.get_or_init(|| {
            std::env::var("KDCP_J2K_QUALITY_LAMBDA")
                .ok()
                .and_then(|v| v.parse().ok())
        });
        Some(o.map_or(base, |v| {
            if self == Quality::High {
                v * HIGH_RATIO
            } else {
                v
            }
        }))
    }
}

/// Calibrated 2026-10-17 on 60 s of Tears of Steel (2K scope): λ 1024 gave 439 MB, mean
/// 58.7 Mbit/s, against easyDCP 4.3.5's 426 MB (mean 56.8) at its "250 Mbps" setting.
/// Lowered to 990 on 2026-12-09 when Standard's early-stop margin went from 0.5 to 0.7 (see
/// `native::encoder`): the same size as 1024 gave before (−0.4%, −0.05 dB), about 10% faster.
const STANDARD_LAMBDA_2K: f64 = 990.0;
/// Calibrated 2026-10-17 on 30 s of Tears of Steel 4K in a flat 3996×2160 container: easyDCP wrote
/// 739 MB (mean 197 Mbit/s); λ 1280 gave 754 MB and 1536 gave 717 MB, so about 1380. Lowered to
/// 1150 with the 0.7 early-stop margin (2026-12-09): same size as 1380 before (−0.3%, −0.06 dB).
const STANDARD_LAMBDA_4K: f64 = 1150.0;
/// High keeps a quarter of Standard's original threshold (1024 / 1380): about 105 Mbit/s at 2K on
/// the same footage. It keeps the 0.5 early-stop margin, so its λ didn't move with Standard's.
const HIGH_LAMBDA_2K: f64 = 256.0;
const HIGH_LAMBDA_4K: f64 = 345.0;
/// High's share of an overridden (`KDCP_J2K_QUALITY_LAMBDA`) Standard threshold.
const HIGH_RATIO: f64 = 0.25;

/// DCI ceiling on picture bit rate.
pub const MAX_BITRATE_MBPS: u32 = 250;
/// Ceiling when higher bit rates are enabled (what easyDCP's "Enable Higher Bit Rates" allows).
pub const MAX_HIGHER_BITRATE_MBPS: u32 = 500;
/// Ratio of the per-component limit to the whole-codestream limit: 1 041 666 / 1 302 083.
const COMPONENT_FRACTION: f64 = 0.8;

impl J2kParams {
    pub fn cinema_2k(bitrate_mbps: u32, frame_rate: FrameRate) -> Self {
        J2kParams {
            profile: Profile::Cinema2K,
            bitrate_mbps,
            frame_rate,
            allow_higher_bitrate: false,
            quality: Quality::Maximum,
            viewing_distance: None,
        }
    }

    pub fn cinema_4k(bitrate_mbps: u32, frame_rate: FrameRate) -> Self {
        J2kParams {
            profile: Profile::Cinema4K,
            bitrate_mbps,
            frame_rate,
            allow_higher_bitrate: false,
            quality: Quality::Maximum,
            viewing_distance: None,
        }
    }

    pub fn with_quality(mut self, quality: Quality) -> Self {
        self.quality = quality;
        self
    }

    pub fn with_viewing_distance(mut self, picture_heights: Option<f64>) -> Self {
        self.viewing_distance = picture_heights;
        self
    }

    /// Allow bit rates above the DCI limit (not DCI-compliant output).
    pub fn with_higher_bitrates(mut self, allow: bool) -> Self {
        self.allow_higher_bitrate = allow;
        self
    }

    /// The highest bit rate this setting accepts.
    pub fn bitrate_cap_mbps(&self) -> u32 {
        if self.allow_higher_bitrate {
            MAX_HIGHER_BITRATE_MBPS
        } else {
            MAX_BITRATE_MBPS
        }
    }

    /// Byte budget for one frame's codestream at the target bit rate.
    pub fn max_codestream_bytes(&self) -> usize {
        let bits = self.bitrate_mbps.min(self.bitrate_cap_mbps()) as f64 * 1_000_000.0;
        (bits / 8.0 / self.frame_rate.fps() as f64).floor() as usize
    }

    /// Byte limit for any single component: the DCI limit (80% of the 250 Mbit/s frame size),
    /// never more than this frame's own budget. It does not shrink with a lower target bit rate:
    /// the total budget already bounds every component, and a stricter per-component cap would
    /// only cost quality on frames whose energy sits in one component.
    pub fn max_component_bytes(&self) -> usize {
        if self.allow_higher_bitrate {
            // Outside the DCI limits: only the frame budget bounds a component.
            return self.max_codestream_bytes();
        }
        let dci_frame = MAX_BITRATE_MBPS as f64 * 1_000_000.0 / 8.0 / self.frame_rate.fps() as f64;
        let dci_component = (dci_frame.floor() * COMPONENT_FRACTION).floor() as usize;
        dci_component.min(self.max_codestream_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dci_limits_at_250_mbps_24fps() {
        let p = J2kParams::cinema_2k(250, FrameRate::FPS_24);
        assert_eq!(p.max_codestream_bytes(), 1_302_083);
        assert_eq!(p.max_component_bytes(), 1_041_666);
    }

    #[test]
    fn component_limit_is_the_dci_limit_at_any_bitrate() {
        let p = J2kParams::cinema_2k(100, FrameRate::FPS_24);
        assert_eq!(p.max_codestream_bytes(), 520_833);
        // Never above the frame's own budget, but not 80% of it either.
        assert_eq!(p.max_component_bytes(), 520_833);
        let p = J2kParams::cinema_2k(200, FrameRate::FPS_24);
        assert_eq!(p.max_component_bytes(), 1_041_666);
        let p = J2kParams::cinema_2k(250, FrameRate::FPS_24);
        assert_eq!(p.max_component_bytes(), 1_041_666);
    }

    #[test]
    fn higher_bitrates_are_opt_in_and_capped_at_500() {
        let p = J2kParams::cinema_2k(500, FrameRate::FPS_24);
        assert_eq!(
            p.max_codestream_bytes(),
            1_302_083,
            "capped at 250 by default"
        );
        let p = p.with_higher_bitrates(true);
        assert_eq!(p.max_codestream_bytes(), 2_604_166);
        assert_eq!(p.max_component_bytes(), 2_604_166);
        let p = J2kParams::cinema_2k(900, FrameRate::FPS_24).with_higher_bitrates(true);
        assert_eq!(p.max_codestream_bytes(), 2_604_166, "capped at 500");
    }

    #[test]
    fn quality_floors_are_ordered() {
        for profile in [Profile::Cinema2K, Profile::Cinema4K] {
            assert_eq!(Quality::Maximum.lambda_floor(profile), None);
            let (s, h) = (
                Quality::Standard.lambda_floor(profile),
                Quality::High.lambda_floor(profile),
            );
            assert!(h.unwrap() < s.unwrap(), "High keeps more than Standard");
        }
        assert!(
            Quality::Standard.lambda_floor(Profile::Cinema4K)
                > Quality::Standard.lambda_floor(Profile::Cinema2K),
            "4K needs a higher threshold for the same size as easyDCP"
        );
        assert_eq!(
            Quality::default(),
            Quality::Maximum,
            "library default is the old behaviour"
        );
    }

    #[test]
    fn bitrate_is_capped() {
        let p = J2kParams::cinema_2k(400, FrameRate::FPS_24);
        assert_eq!(p.max_codestream_bytes(), 1_302_083);
    }

    #[test]
    fn default_150_mbps() {
        let p = J2kParams::cinema_2k(150, FrameRate::FPS_25);
        assert_eq!(p.max_codestream_bytes(), 750_000);
    }
}
