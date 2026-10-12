//! Presets: a job written down as TOML. A few come with Ketkino; any folder of `.toml` files
//! adds more.

use crate::job::{AudioFilterSpec, Fit, Resume, TranscodeJob, VideoFilterSpec};
use ketkino_codec::{EncoderSettings, RateControl};
use ketkino_core::{CodecId, ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, Error, Rational, Result, TransferFunction};
use ketkino_format::{ContainerKind, MuxOptions};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// File name extension of the output (`mp4`, `mov`, ...); also what picks the container.
    pub extension: String,
    /// Force a container (`mp4`, `mov`, `mkv`, `mxf`, `wav`, `png`, `tiff`, `dpx`) when the extension isn't enough.
    pub container: Option<String>,
    #[serde(default)]
    pub faststart: bool,
    pub video: Option<VideoPreset>,
    pub audio: Option<AudioPreset>,
    /// Cut the encode into pieces that can be resumed, this many seconds each.
    pub resume_segment_seconds: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoPreset {
    /// `h264`, `hevc`, `prores`, `dnxhr`, `png`, `tiff`, `dpx`.
    pub codec: String,
    pub profile: Option<String>,
    /// Constant quality (H.264: CRF).
    pub crf: Option<f32>,
    /// With `max_bitrate_kbps`: variable bitrate; alone: constant.
    pub bitrate_kbps: Option<u32>,
    pub max_bitrate_kbps: Option<u32>,
    pub gop: Option<u32>,
    pub bframes: Option<u8>,
    /// `speed`, `balanced` or `quality` (software H.264).
    pub preset: Option<String>,
    /// H.264 on the media engine (default `true`; `false` for the software encoder).
    pub hardware: Option<bool>,
    pub level: Option<u8>,
    pub threads: Option<usize>,
    pub size: Option<[u32; 2]>,
    pub fit: Option<Fit>,
    /// `25`, `24000/1001`, `23.976`.
    pub fps: Option<String>,
    /// Never faster than this: a faster source is cut by a whole number.
    pub max_fps: Option<f64>,
    /// Tag the output as `pq`, `hlg` or `sdr` (BT.2020 or BT.709); no tone mapping.
    pub hdr: Option<String>,
    #[serde(default, rename = "filter")]
    pub filters: Vec<VideoFilterSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPreset {
    /// `aac`, `pcm16`, `pcm24`, `pcm32`, `pcmf32`.
    pub codec: String,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    #[serde(default, rename = "filter")]
    pub filters: Vec<AudioFilterSpec>,
}

pub fn video_codec(name: &str) -> Result<CodecId> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "h264" | "avc" => CodecId::H264,
        "hevc" | "h265" => CodecId::Hevc,
        "prores" => CodecId::ProRes,
        "dnxhr" | "dnxhd" => CodecId::Dnxhd,
        "png" => CodecId::Png,
        "tiff" => CodecId::Tiff,
        "dpx" => CodecId::Dpx,
        other => return Err(Error::unsupported(format!("video codec \"{other}\" (h264, hevc, prores, dnxhr, png, tiff, dpx)"))),
    })
}

pub fn audio_codec(name: &str) -> Result<CodecId> {
    let pcm = |bits, float| CodecId::Pcm { bits, float, big_endian: false, signed: bits > 8 };
    Ok(match name.to_ascii_lowercase().as_str() {
        "aac" => CodecId::Aac,
        "pcm16" => pcm(16, false),
        "pcm24" => pcm(24, false),
        "pcm32" => pcm(32, false),
        "pcmf32" => pcm(32, true),
        other => return Err(Error::unsupported(format!("audio codec \"{other}\" (aac, pcm16, pcm24, pcm32, pcmf32)"))),
    })
}

/// `25`, `24000/1001`, `23.976`, `29.97`, `59.94`.
pub fn parse_rate(s: &str) -> Option<Rational> {
    let s = s.trim();
    if let Some((n, d)) = s.split_once('/') {
        return Some(Rational::new(n.trim().parse().ok()?, d.trim().parse().ok()?)).filter(|r| r.num > 0);
    }
    let v: f64 = s.parse().ok()?;
    let ntsc = [(23.976, 24000), (29.97, 30000), (47.952, 48000), (59.94, 60000), (119.88, 120000)];
    if let Some((_, n)) = ntsc.iter().find(|(r, _)| (v - r).abs() < 0.0015) {
        return Some(Rational::new(*n, 1001));
    }
    (v > 0.0 && (v.fract().abs() < 1e-9))
        .then(|| Rational::new(v as i64, 1))
        .or_else(|| Some(Rational::new((v * 1000.0).round() as i64, 1000)).filter(|r| r.num > 0))
}

/// Colour tags for HDR10 (`pq`), HLG (`hlg`) or SDR (`sdr`) output. Only the tags: pictures
/// aren't changed.
pub fn colour_tags(kind: &str) -> Result<ColourInfo> {
    let hdr = |transfer| ColourInfo {
        primaries: ColourPrimaries::Bt2020,
        transfer,
        matrix: ColourMatrix::Bt2020Ncl,
        range: ColourRange::Limited,
        mastering: None,
        max_cll: None,
    };
    match kind.to_ascii_lowercase().as_str() {
        "pq" | "hdr10" => Ok(hdr(TransferFunction::Pq)),
        "hlg" => Ok(hdr(TransferFunction::Hlg)),
        "sdr" | "bt709" => Ok(ColourInfo::BT709_LIMITED),
        other => Err(Error::unsupported(format!("hdr tag \"{other}\" (pq, hlg, sdr)"))),
    }
}

fn container(name: &str) -> Result<ContainerKind> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "mp4" => ContainerKind::Mp4,
        "mov" => ContainerKind::Mov,
        "mkv" | "matroska" => ContainerKind::Matroska,
        "mxf" => ContainerKind::Mxf,
        "wav" => ContainerKind::Wav,
        "png" => ContainerKind::Png,
        "tiff" => ContainerKind::Tiff,
        "dpx" => ContainerKind::Dpx,
        other => return Err(Error::unsupported(format!("container \"{other}\""))),
    })
}

impl Preset {
    pub fn from_toml(text: &str) -> Result<Preset> {
        toml::from_str(text).map_err(|e| Error::invalid(format!("preset: {e}")))
    }

    pub fn load(path: &Path) -> Result<Preset> {
        Preset::from_toml(&std::fs::read_to_string(path)?).map_err(|e| Error::invalid(format!("{}: {e}", path.display())))
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    /// The job this preset describes.
    pub fn job(&self) -> Result<TranscodeJob> {
        let mut job = TranscodeJob { mux: MuxOptions { faststart: self.faststart, ..Default::default() }, ..Default::default() };
        if let Some(c) = &self.container {
            job.container = Some(container(c)?);
        }
        if let Some(sec) = self.resume_segment_seconds {
            job.resume = Some(Resume { segment_seconds: sec });
        }
        if let Some(v) = &self.video {
            let mut s = EncoderSettings { profile: v.profile.clone(), preset: v.preset.clone(), level: v.level, ..Default::default() };
            s.rate = match (v.crf, v.bitrate_kbps, v.max_bitrate_kbps) {
                (Some(q), _, _) => RateControl::Quality(q),
                (None, Some(t), Some(m)) => RateControl::Vbr { target_kbps: t, max_kbps: m },
                (None, Some(k), None) => RateControl::Cbr { kbps: k },
                _ => RateControl::Default,
            };
            s.gop = v.gop.unwrap_or(0);
            s.bframes = v.bframes.unwrap_or(0);
            s.hardware = v.hardware.unwrap_or(true);
            s.threads = v.threads.unwrap_or(0);
            job.video = Some((video_codec(&v.codec)?, s));
            job.size = v.size.map(|[w, h]| (w, h));
            job.fit = v.fit.unwrap_or_default();
            if let Some(f) = &v.fps {
                job.frame_rate = Some(parse_rate(f).ok_or_else(|| Error::invalid(format!("frame rate \"{f}\"")))?);
            }
            job.max_frame_rate = v.max_fps;
            if let Some(h) = &v.hdr {
                job.colour = Some(colour_tags(h)?);
            }
            job.video_filters = v.filters.clone();
        }
        if let Some(a) = &self.audio {
            let mut s = EncoderSettings::default();
            if let Some(k) = a.bitrate_kbps {
                s.rate = RateControl::Cbr { kbps: k };
            }
            job.audio = Some((audio_codec(&a.codec)?, s));
            job.audio_filters = a.filters.clone();
            // Rate and channels first, then the user's steps, then loudness.
            let mut chain = Vec::new();
            if let Some(c) = a.channels {
                chain.push(AudioFilterSpec::Remix { channels: c });
            }
            if let Some(r) = a.sample_rate {
                chain.push(AudioFilterSpec::Resample { rate: r });
            }
            chain.append(&mut job.audio_filters);
            job.audio_filters = chain;
        }
        Ok(job)
    }

    /// Where the output of `input` goes: `dir/<stem>.<extension>`, with `suffix` before the
    /// extension when given (several presets on one input).
    pub fn output_path(&self, input: &Path, dir: &Path, suffix: Option<&str>) -> PathBuf {
        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
        let name = match suffix {
            Some(s) => format!("{stem}_{s}.{}", self.extension),
            None => format!("{stem}.{}", self.extension),
        };
        dir.join(name)
    }
}

const BUILTIN: &[(&str, &str)] = &[
    ("h264-1080p-web", include_str!("../presets/h264-1080p-web.toml")),
    ("h264-720p-web", include_str!("../presets/h264-720p-web.toml")),
    ("h264-1080p-sdr-from-hdr", include_str!("../presets/h264-1080p-sdr-from-hdr.toml")),
    ("hevc-4k-hdr", include_str!("../presets/hevc-4k-hdr.toml")),
    ("prores-422hq-master", include_str!("../presets/prores-422hq-master.toml")),
    ("prores-proxy", include_str!("../presets/prores-proxy.toml")),
    ("dnxhr-hqx", include_str!("../presets/dnxhr-hqx.toml")),
    ("broadcast-r128", include_str!("../presets/broadcast-r128.toml")),
    ("review-burnin", include_str!("../presets/review-burnin.toml")),
    ("png-sequence", include_str!("../presets/png-sequence.toml")),
];

/// The presets that come with Ketkino.
pub fn builtin_presets() -> Vec<Preset> {
    BUILTIN.iter().filter_map(|(_, text)| Preset::from_toml(text).ok()).collect()
}

/// A built-in preset by name.
pub fn builtin_preset(name: &str) -> Option<Preset> {
    BUILTIN.iter().find(|(n, _)| *n == name).and_then(|(_, t)| Preset::from_toml(t).ok())
}

/// Every `.toml` preset in a folder, by file name; ones that don't parse are reported.
pub fn load_dir(dir: &Path) -> Vec<(PathBuf, Result<Preset>)> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "toml")).collect();
        files.sort();
        for f in files {
            let p = Preset::load(&f);
            out.push((f, p));
        }
    }
    out
}

/// A preset by name or path: a `.toml` file, or the name of a built-in.
pub fn find_preset(name_or_path: &str) -> Result<Preset> {
    if name_or_path.ends_with(".toml") || Path::new(name_or_path).exists() {
        return Preset::load(Path::new(name_or_path));
    }
    builtin_preset(name_or_path).ok_or_else(|| {
        let names: Vec<&str> = BUILTIN.iter().map(|(n, _)| *n).collect();
        Error::invalid(format!("no preset called \"{name_or_path}\" (built in: {})", names.join(", ")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_preset_parses_and_makes_a_job() {
        let presets = builtin_presets();
        assert_eq!(presets.len(), BUILTIN.len(), "a built-in preset does not parse");
        for p in &presets {
            let job = p.job().unwrap_or_else(|e| panic!("{}: {e}", p.name));
            assert!(job.video.is_some() || job.audio.is_some(), "{}", p.name);
            assert!(BUILTIN.iter().any(|(n, _)| *n == p.name), "the file name and the name differ for {}", p.name);
        }
    }

    #[test]
    fn a_preset_becomes_the_job_it_says() {
        let p = builtin_preset("broadcast-r128").unwrap();
        let j = p.job().unwrap();
        assert_eq!(j.size, Some((1920, 1080)));
        assert_eq!(j.frame_rate, Some(Rational::new(25, 1)));
        assert_eq!(j.fit, Fit::Letterbox);
        assert!(matches!(j.video_filters[0], VideoFilterSpec::Deinterlace { .. }));
        // Channels and rate first, then the preset's own filters.
        assert_eq!(j.audio_filters[0], AudioFilterSpec::Remix { channels: 2 });
        assert_eq!(j.audio_filters[1], AudioFilterSpec::Resample { rate: 48000 });
        assert!(matches!(j.audio_filters[2], AudioFilterSpec::Loudnorm { target_lufs, .. } if target_lufs == -23.0));
        let (codec, s) = j.video.unwrap();
        assert_eq!((codec, s.rate, s.gop), (CodecId::H264, RateControl::Quality(18.0), 50));
    }

    #[test]
    fn rates_parse() {
        assert_eq!(parse_rate("25"), Some(Rational::new(25, 1)));
        assert_eq!(parse_rate("23.976"), Some(Rational::new(24000, 1001)));
        assert_eq!(parse_rate("59.94"), Some(Rational::new(60000, 1001)));
        assert_eq!(parse_rate("30000/1001"), Some(Rational::new(30000, 1001)));
        assert_eq!(parse_rate("0"), None);
        assert_eq!(parse_rate("x"), None);
    }

    #[test]
    fn typos_are_errors() {
        let e = Preset::from_toml("name = \"x\"\nextension = \"mp4\"\n[video]\ncodec = \"h264\"\ncfr = 20\n").unwrap_err();
        assert!(e.to_string().contains("cfr"), "{e}");
        assert!(video_codec("vp9").is_err());
        assert!(find_preset("nope").unwrap_err().to_string().contains("h264-1080p-web"));
    }

    #[test]
    fn a_preset_survives_toml_roundtrip() {
        for p in builtin_presets() {
            assert_eq!(Preset::from_toml(&p.to_toml()).unwrap(), p, "{}", p.name);
        }
    }

    #[test]
    fn output_names() {
        let p = builtin_preset("prores-422hq-master").unwrap();
        assert_eq!(p.output_path(Path::new("/in/a b.mp4"), Path::new("/out"), None), PathBuf::from("/out/a b.mov"));
        assert_eq!(p.output_path(Path::new("/in/x.mkv"), Path::new("/out"), Some("prores")), PathBuf::from("/out/x_prores.mov"));
    }
}
