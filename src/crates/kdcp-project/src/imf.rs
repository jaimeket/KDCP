//! What comes out of a make: a DCP, or an IMF package (Application 2E) with these settings.

use kdcp_core::{FrameRate, Rational};
use serde::{Deserialize, Serialize};

use crate::{Error, Film, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    #[default]
    Dcp,
    /// IMF (SMPTE ST 2067). The film's DCP settings for the picture, signing and encryption
    /// don't apply; [`ImfSettings`] do.
    Imf,
}

/// Picture size of an IMF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImfSize {
    /// 1920×1080.
    #[default]
    Hd,
    /// 3840×2160.
    Uhd,
    /// 2048×1080.
    #[serde(rename = "2k", alias = "2K")]
    TwoK,
    /// 4096×2160.
    #[serde(rename = "4k", alias = "4K")]
    FourK,
}

impl ImfSize {
    pub const ALL: [ImfSize; 4] = [ImfSize::Hd, ImfSize::Uhd, ImfSize::TwoK, ImfSize::FourK];

    pub fn size(self) -> (u32, u32) {
        match self {
            ImfSize::Hd => (1920, 1080),
            ImfSize::Uhd => (3840, 2160),
            ImfSize::TwoK => (2048, 1080),
            ImfSize::FourK => (4096, 2160),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ImfSize::Hd => "HD",
            ImfSize::Uhd => "UHD",
            ImfSize::TwoK => "2K",
            ImfSize::FourK => "4K",
        }
    }
}

/// How the samples are stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImfSampling {
    /// Y'CbCr 4:2:2, 10 bits, video range: what broadcasters and most platforms ask for.
    #[default]
    #[serde(rename = "yuv422_10")]
    Yuv422x10,
    /// R'G'B' 4:4:4, 10 bits, full range.
    #[serde(rename = "rgb10")]
    Rgb10,
    /// R'G'B' 4:4:4, 12 bits, full range.
    #[serde(rename = "rgb12")]
    Rgb12,
}

impl ImfSampling {
    pub const ALL: [ImfSampling; 3] = [
        ImfSampling::Yuv422x10,
        ImfSampling::Rgb10,
        ImfSampling::Rgb12,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ImfSampling::Yuv422x10 => "4:2:2 10-bit",
            ImfSampling::Rgb10 => "RGB 4:4:4 10-bit",
            ImfSampling::Rgb12 => "RGB 4:4:4 12-bit",
        }
    }

    pub fn depth(self) -> u8 {
        match self {
            ImfSampling::Rgb12 => 12,
            _ => 10,
        }
    }
}

/// Colour space of the pictures, both standard dynamic range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImfColourSpace {
    #[default]
    Rec709,
    Rec2020,
}

impl ImfColourSpace {
    pub const ALL: [ImfColourSpace; 2] = [ImfColourSpace::Rec709, ImfColourSpace::Rec2020];

    pub fn label(self) -> &'static str {
        match self {
            ImfColourSpace::Rec709 => "Rec. 709",
            ImfColourSpace::Rec2020 => "Rec. 2020",
        }
    }
}

/// Highest bandwidth of a lossy IMF picture, Mbit/s (the highest JPEG2000 sublevel allows far
/// more; no player is known to need it).
pub const IMF_MAX_MBPS: u32 = 1600;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImfSettings {
    pub size: ImfSize,
    pub samples: ImfSampling,
    pub colour: ImfColourSpace,
    /// Reversible JPEG2000: decodes to exactly the samples that went in.
    pub lossless: bool,
    /// Bandwidth of lossy pictures.
    pub bandwidth_mbps: u32,
    /// 23.976, 29.97 or 59.94 fps instead of 24, 30 or 60. `None`: as the content has it.
    pub fractional_rate: Option<bool>,
}

impl Default for ImfSettings {
    fn default() -> Self {
        ImfSettings {
            size: ImfSize::default(),
            samples: ImfSampling::default(),
            colour: ImfColourSpace::default(),
            lossless: false,
            bandwidth_mbps: 200,
            fractional_rate: None,
        }
    }
}

impl Film {
    pub fn is_imf(&self) -> bool {
        self.output_format == OutputFormat::Imf
    }

    /// The exact frame rate of the output. A DCP's is whole; an IMF's can be 1000/1001 of it.
    pub fn edit_rate(&self) -> Rational {
        let whole = self.frame_rate();
        if self.is_imf() && self.fractional(whole) {
            Rational::new(whole.fps() as i64 * 1000, 1001).expect("non-zero")
        } else {
            whole.as_rational()
        }
    }

    fn fractional(&self, rate: FrameRate) -> bool {
        // There is no 24.975 or 49.95 fps.
        if rate.fps().is_multiple_of(25) {
            return false;
        }
        self.imf.fractional_rate.unwrap_or_else(|| {
            self.content
                .iter()
                .filter(|c| c.has_video())
                .find_map(|c| c.frame_rate())
                // Halves and doubles too: 59.94 content in a 29.97 IMF.
                .is_some_and(|r| {
                    let n = r.to_f64() * 1.001;
                    (n - n.round()).abs() < 1e-4 && (r.to_f64() - n.round()).abs() > 1e-3
                })
        })
    }

    /// Why these settings can't make an Application 2E package.
    pub fn check_imf(&self) -> Result<()> {
        let bad = |m: String| Err(Error::Invalid(m));
        let s = &self.imf;
        if self.frame_rate() == FrameRate::FPS_48 {
            return bad(
                "IMF Application 2E has no 48 fps: set dcp.frame_rate to 24, 25, 30, 50 or 60"
                    .into(),
            );
        }
        if s.samples == ImfSampling::Yuv422x10 && s.size == ImfSize::FourK {
            return bad(
                "IMF 4:2:2 pictures are at most 3840×2160: set imf.size to uhd, or imf.samples \
                 to rgb10 or rgb12"
                    .into(),
            );
        }
        if !s.lossless && !(1..=IMF_MAX_MBPS).contains(&s.bandwidth_mbps) {
            return bad(format!("imf.bandwidth_mbps must be 1 to {IMF_MAX_MBPS}"));
        }
        if self.dcp.encrypted {
            return bad(
                "IMF packages are not encrypted: turn dcp.encrypted off (protect the files \
                 themselves instead)"
                    .into(),
            );
        }
        if self.dcp.three_d {
            return bad("3D IMF is not supported: turn dcp.three_d off".into());
        }
        if self.sign_language.is_some() {
            return bad(
                "sign language video is a DCP feature (sound channel 15): remove it for IMF".into(),
            );
        }
        if self.immersive_audio.is_some() {
            return bad("immersive audio is only for DCPs so far: remove it for IMF".into());
        }
        Ok(())
    }

    /// Folder name of an IMF package. `date` is `YYYYMMDD`.
    pub(crate) fn imf_name(&self, date: &str) -> String {
        let kind = if self.reference.is_some() {
            "IMF-SUPPLEMENTAL"
        } else {
            "IMF"
        };
        crate::safe_name(&format!(
            "{}_{kind}_{}_{date}",
            self.name,
            self.imf.size.label()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Content, ContentType, Examined, ExaminedVideo};

    fn film(num: i64, den: i64) -> Film {
        let mut film = Film::new("A film");
        film.output_format = OutputFormat::Imf;
        let mut c = Content::new("m.mov");
        c.set_examined(
            Examined {
                kind: ContentType::Movie,
                video: Some(ExaminedVideo {
                    width: 1920,
                    height: 1080,
                    frame_rate: Rational::new(num, den).unwrap(),
                    sample_aspect: Rational::integer(1),
                    frames: 101,
                    colour_space: "bt709".into(),
                    full_range: false,
                }),
                ..Examined::default()
            },
            6,
        );
        film.content.push(c);
        film
    }

    #[test]
    fn the_rate_follows_the_content() {
        let rate = |n, d| film(n, d).edit_rate();
        let r = |n, d| Rational::new(n, d).unwrap();
        assert_eq!(rate(24_000, 1001), r(24_000, 1001));
        assert_eq!(rate(30_000, 1001), r(30_000, 1001));
        assert_eq!(rate(2997, 100), r(30_000, 1001));
        assert_eq!(rate(24, 1), r(24, 1));
        assert_eq!(rate(25, 1), r(25, 1));
        let mut f = film(24, 1);
        f.imf.fractional_rate = Some(true);
        assert_eq!(f.edit_rate(), r(24_000, 1001));
        // A DCP never has a fractional rate.
        f.output_format = OutputFormat::Dcp;
        assert_eq!(f.edit_rate(), r(24, 1));
    }

    #[test]
    fn fractional_content_plays_at_its_own_speed_and_ends_on_a_sample() {
        let f = film(24_000, 1001);
        let p = crate::playlist::Playlist::new(&f);
        assert!(!p.pieces[0].frc.changes_speed());
        assert_eq!(p.length, 101);
        // 29.97 fps: 1601.6 samples in a frame, so the length is a multiple of five.
        let p = crate::playlist::Playlist::new(&film(30_000, 1001));
        assert!(!p.pieces[0].frc.changes_speed());
        assert_eq!((p.pieces[0].length, p.length), (101, 105));
    }

    #[test]
    fn refuses_what_application_2e_cannot_hold() {
        let mut f = film(24, 1);
        assert!(f.check_imf().is_ok());
        f.imf.size = ImfSize::FourK;
        assert!(f.check_imf().unwrap_err().to_string().contains("3840"));
        f.imf.samples = ImfSampling::Rgb12;
        assert!(f.check_imf().is_ok());
        f.dcp.encrypted = true;
        assert!(f.check_imf().is_err());
    }

    #[test]
    fn settings_have_plain_names() {
        let mut f = Film::default();
        for a in [
            "output_format=imf",
            "imf.size=2k",
            "imf.samples=rgb12",
            "imf.colour=rec2020",
            "imf.lossless=true",
        ] {
            crate::set::apply(&mut f, a).unwrap_or_else(|e| panic!("{a}: {e}"));
        }
        assert_eq!(f.container_size(), (2048, 1080));
        assert!(f.imf.lossless && f.imf.colour == ImfColourSpace::Rec2020);
    }
}
