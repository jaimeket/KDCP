//! DCP verification: structure, sizes, hashes, signatures, reel consistency, track files and
//! JPEG2000 conformance. Produces a report the Player and CLI show (and serialise as JSON).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use kdcp_core::FrameRate;
use kdcp_j2k::inspect::{dci_violations, parse as parse_j2k};
use kdcp_j2k::{J2kParams, Profile};
use kdcp_mxf::iab::FrameHeader;
use kdcp_mxf::sync::{self, SyncUnit};
use kdcp_mxf::{Descriptor, TrackFile};
use serde::Serialize;

use crate::hash::hash_file;
use crate::reader::Dcp;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub severity: Severity,
    /// Stable machine-readable code, e.g. `hash-mismatch`.
    pub code: &'static str,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub findings: Vec<Finding>,
}

impl Report {
    fn push(&mut self, severity: Severity, code: &'static str, message: impl Into<String>) {
        self.findings.push(Finding {
            severity,
            code,
            message: message.into(),
        });
    }

    pub fn errors(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
    }

    pub fn is_ok(&self) -> bool {
        self.errors().next().is_none()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Re-hash every file (slow for features, but the only way to catch corruption).
    pub check_hashes: bool,
    /// How many picture frames per reel to check against the DCI JPEG2000 profile.
    pub j2k_frames_per_reel: usize,
    /// The DCP was made with "higher bit rates" on purpose: frames above the DCI size limit
    /// are a warning (`j2k-over-dci`), not an error. Everything else is still checked.
    pub allow_higher_bitrate: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            check_hashes: true,
            j2k_frames_per_reel: 3,
            allow_higher_bitrate: false,
        }
    }
}

pub fn verify(dir: &Path, options: &Options) -> Report {
    verify_with_references(dir, &[], options)
}

/// Verifies a version file together with the folders whose assets it references (its OV):
/// the VF's own files are checked in full, and the assets it takes from the OV must exist
/// there and match the CPL (durations, key ids, MXF ids, picture profile). The OV's own
/// packing lists, hashes and CPLs are not re-checked: verify the OV on its own for that.
pub fn verify_with_references(dir: &Path, references: &[PathBuf], options: &Options) -> Report {
    let mut r = Report::default();
    let mut dcp = match Dcp::open(dir) {
        Ok(d) => d,
        Err(e) => {
            r.push(Severity::Error, "unreadable", e.to_string());
            return r;
        }
    };
    let mut ref_hashes = HashMap::new();
    for reference in references {
        match Dcp::open(reference) {
            Ok(ov) => {
                for pkl in &ov.pkls {
                    for a in &pkl.pkl.assets {
                        ref_hashes.insert(a.id, a.hash.clone());
                    }
                }
                for (id, path) in ov.assets {
                    dcp.assets.entry(id).or_insert(path);
                }
            }
            Err(e) => r.push(
                Severity::Error,
                "unreadable-reference",
                format!("{}: {e}", reference.display()),
            ),
        }
    }
    if dcp.cpls.is_empty() {
        r.push(
            Severity::Error,
            "no-cpl",
            "the package has no composition playlist",
        );
    }
    if !dir.join("VOLINDEX.xml").is_file() && !dir.join("VOLINDEX").is_file() {
        r.push(Severity::Warning, "no-volindex", "VOLINDEX is missing");
    }

    // Packing lists: files, sizes, hashes, signatures.
    let mut listed = HashSet::new();
    for pkl in &dcp.pkls {
        check_signature(&mut r, "PKL", &pkl.path, &pkl.xml, pkl.signed);
        for a in &pkl.pkl.assets {
            listed.insert(a.id);
            let Some(path) = dcp.assets.get(&a.id) else {
                r.push(
                    Severity::Error,
                    "asset-not-in-assetmap",
                    format!("PKL asset {} is not in the ASSETMAP", a.id),
                );
                continue;
            };
            let Ok(meta) = std::fs::metadata(path) else {
                r.push(
                    Severity::Error,
                    "missing-file",
                    format!("{} is missing", path.display()),
                );
                continue;
            };
            if meta.len() != a.size {
                r.push(
                    Severity::Error,
                    "size-mismatch",
                    format!("{}: {} bytes, PKL says {}", name(path), meta.len(), a.size),
                );
            }
            if options.check_hashes {
                match hash_file(path, |_| {}) {
                    Ok(h) if h == a.hash => {}
                    Ok(_) => r.push(
                        Severity::Error,
                        "hash-mismatch",
                        format!("{} does not match its PKL hash", name(path)),
                    ),
                    Err(e) => r.push(
                        Severity::Error,
                        "unreadable",
                        format!("{}: {e}", name(path)),
                    ),
                }
            }
        }
    }

    // Composition playlists.
    for cf in &dcp.cpls {
        let cpl = &cf.cpl;
        check_signature(&mut r, "CPL", &cf.path, &cf.xml, cf.signed);
        if dcp.standard == crate::Standard::Smpte {
            check_bv21_naming(&mut r, &dcp, cf);
        }
        if let Some(m) = &cpl.metadata {
            for p in sound_position_problems(&m.main_sound_configuration) {
                r.push(
                    Severity::Warning,
                    "sound-channel-position",
                    format!("CPL {}: MainSoundConfiguration {p}", cpl.id),
                );
            }
        }
        if !listed.contains(&cpl.id) {
            r.push(
                Severity::Error,
                "cpl-not-in-pkl",
                format!("CPL {} is not listed in any PKL", cpl.id),
            );
        }
        if cpl.reels.is_empty() {
            r.push(
                Severity::Error,
                "no-reels",
                format!("CPL {} has no reels", cpl.id),
            );
        }
        let mut edit_rates = HashSet::new();
        for (i, reel) in cpl.reels.iter().enumerate() {
            let assets: Vec<_> = reel.assets().collect();
            let durations: HashSet<u64> = assets.iter().map(|a| a.duration).collect();
            if durations.len() > 1 {
                r.push(
                    Severity::Error,
                    "reel-duration-mismatch",
                    format!(
                        "reel {}: assets have different durations {durations:?}",
                        i + 1
                    ),
                );
            }
            for a in &assets {
                if dcp.standard == crate::Standard::Smpte && a.hash.is_none() {
                    r.push(
                        Severity::Error,
                        "cpl-asset-no-hash",
                        format!(
                            "reel {}: asset {} has no <Hash> in the CPL (Bv2.1)",
                            i + 1,
                            a.id
                        ),
                    );
                }
                edit_rates.insert(a.edit_rate);
                if a.entry_point + a.duration > a.intrinsic_duration {
                    r.push(
                        Severity::Error,
                        "duration-out-of-range",
                        format!("reel {}: asset {} plays past its end", i + 1, a.id),
                    );
                }
                if a.duration < 24 {
                    r.push(
                        Severity::Warning,
                        "short-reel",
                        format!("reel {}: asset {} is shorter than one second", i + 1, a.id),
                    );
                }
                if !listed.contains(&a.id) {
                    match (ref_hashes.get(&a.id), &a.hash) {
                        (Some(ov), Some(cpl)) if ov != cpl => r.push(
                            Severity::Error,
                            "reference-hash-mismatch",
                            format!(
                                "reel {}: asset {} has a different hash in the CPL than in its OV",
                                i + 1,
                                a.id
                            ),
                        ),
                        (None, _) if !references.is_empty() => r.push(
                            Severity::Error,
                            "asset-not-in-reference",
                            format!(
                                "reel {}: asset {} is in none of the OV folders",
                                i + 1,
                                a.id
                            ),
                        ),
                        _ => {}
                    }
                }
                check_track_file(&mut r, &dcp, a, i + 1, options);
            }
            if let Some(p) = &reel.picture {
                check_pictures(&mut r, &dcp, p, i + 1, options);
            }
            if let Some(a) = &reel.immersive {
                check_immersive(&mut r, &dcp, a, reel.sound.as_ref(), i + 1);
            }
        }
        let immersive = cpl.reels.iter().filter(|r| r.immersive.is_some()).count();
        if immersive > 0 && immersive < cpl.reels.len() {
            r.push(
                Severity::Warning,
                "immersive-some-reels",
                format!(
                    "{immersive} of {} reels have immersive audio (every reel should, ST 429-19)",
                    cpl.reels.len()
                ),
            );
        }
        if edit_rates.len() > 1 {
            r.push(
                Severity::Error,
                "mixed-edit-rates",
                format!("CPL {} mixes edit rates {edit_rates:?}", cpl.id),
            );
        }
        if !cf.xml.contains("CompositionMetadataAsset") && dcp.standard == crate::Standard::Smpte {
            r.push(
                Severity::Warning,
                "no-bv21-metadata",
                "CPL has no composition metadata (required by Bv2.1)",
            );
        }
    }
    if r.findings.is_empty() {
        r.push(Severity::Info, "ok", "no problems found");
    }
    r
}

/// Bv2.1 text rules: a CPL's AnnotationText equals its ContentTitleText, and so does the PKL's
/// AnnotationText for that CPL.
fn check_bv21_naming(r: &mut Report, dcp: &Dcp, cf: &crate::reader::CplFile) {
    let cpl = &cf.cpl;
    if let Some(a) = &cpl.annotation
        && *a != cpl.content_title
    {
        r.push(
            Severity::Error,
            "cpl-annotation-mismatch",
            format!(
                "CPL {}: AnnotationText {a:?} differs from ContentTitleText {:?} (Bv2.1)",
                cpl.id, cpl.content_title
            ),
        );
    }
    for pkl in &dcp.pkls {
        for a in pkl.pkl.assets.iter().filter(|a| a.id == cpl.id) {
            if a.annotation
                .as_deref()
                .is_some_and(|t| t != cpl.content_title)
            {
                r.push(
                    Severity::Error,
                    "pkl-annotation-mismatch",
                    format!(
                        "PKL {}: AnnotationText for CPL {} differs from the CPL's ContentTitleText (Bv2.1)",
                        name(&pkl.path),
                        cpl.id
                    ),
                );
            }
        }
    }
}

/// Speakers listed in a `MainSoundConfiguration` (`71/L,R,C,LFE,Lss,Rss,HI,VIN,-,-,Lrs,Rrs`)
/// away from their SMPTE ST 428-12 channel. Servers that route by channel number would play them
/// from the wrong speaker. Symbols without a fixed channel are not checked.
fn sound_position_problems(config: &str) -> Vec<String> {
    let Some((_, list)) = config.split_once('/') else {
        return Vec::new();
    };
    list.split(',')
        .enumerate()
        .filter_map(|(i, sym)| {
            let want = match sym.trim() {
                "L" => 1,
                "R" => 2,
                "C" => 3,
                "LFE" => 4,
                "Ls" | "Lss" => 5,
                "Rs" | "Rss" => 6,
                "HI" => 7,
                "VIN" => 8,
                "Lrs" => 11,
                "Rrs" => 12,
                _ => return None,
            };
            (i + 1 != want).then(|| {
                format!(
                    "puts {} on channel {}; SMPTE ST 428-12 has it on channel {want}",
                    sym.trim(),
                    i + 1
                )
            })
        })
        .collect()
}

/// Picture sizes Bv2.1 allows (2K then 4K: Flat, Scope, Full).
const BV21_SIZES: [(u32, u32); 6] = [
    (1998, 1080),
    (2048, 858),
    (2048, 1080),
    (3996, 2160),
    (4096, 1716),
    (4096, 2160),
];

fn check_signature(r: &mut Report, what: &str, path: &Path, xml: &str, signed: bool) {
    if !signed {
        r.push(
            Severity::Warning,
            "unsigned",
            format!("{what} {} is not signed", name(path)),
        );
        return;
    }
    if let Err(e) = kdcp_crypto::verify_enveloped(xml) {
        r.push(
            Severity::Error,
            "bad-signature",
            format!("{what} {}: {e}", name(path)),
        );
    }
}

fn check_track_file(
    r: &mut Report,
    dcp: &Dcp,
    a: &crate::cpl::ReelAsset,
    reel: usize,
    _options: &Options,
) {
    let Some(path) = dcp.assets.get(&a.id) else {
        r.push(
            Severity::Error,
            "asset-not-in-assetmap",
            format!("reel {reel}: asset {} is not in the ASSETMAP", a.id),
        );
        return;
    };
    if path.extension().is_some_and(|e| e == "xml") {
        return; // Interop subtitle XML: checked with subtitles (Phase 3).
    }
    let tf = match TrackFile::open(path) {
        Ok(tf) => tf,
        Err(e) => {
            r.push(Severity::Error, "bad-mxf", format!("{}: {e}", name(path)));
            return;
        }
    };
    if tf.asset_id() != a.id {
        r.push(
            Severity::Error,
            "asset-id-mismatch",
            format!(
                "{}: MXF asset id {} but CPL says {}",
                name(path),
                tf.asset_id(),
                a.id
            ),
        );
    }
    if tf.duration() != a.intrinsic_duration {
        r.push(
            Severity::Error,
            "intrinsic-duration-mismatch",
            format!(
                "{}: MXF has {} edit units, CPL says {}",
                name(path),
                tf.duration(),
                a.intrinsic_duration
            ),
        );
    }
    if tf.edit_rate() != a.edit_rate {
        r.push(
            Severity::Error,
            "edit-rate-mismatch",
            format!(
                "{}: MXF edit rate {:?}, CPL says {:?}",
                name(path),
                tf.edit_rate(),
                a.edit_rate
            ),
        );
    }
    if tf.key_id() != a.key_id {
        r.push(
            Severity::Error,
            "key-id-mismatch",
            format!(
                "{}: MXF key id {:?}, CPL says {:?}",
                name(path),
                tf.key_id(),
                a.key_id
            ),
        );
    }
}

/// ST 429-18 and 429-19: the frames, and the sync signal in the main sound.
fn check_immersive(
    r: &mut Report,
    dcp: &Dcp,
    a: &crate::cpl::ReelAsset,
    sound: Option<&crate::cpl::ReelAsset>,
    reel: usize,
) {
    let fps = FrameRate::new(a.edit_rate.0 / a.edit_rate.1.max(1)).ok();
    let mut error = |code, message: String| {
        r.push(Severity::Error, code, format!("reel {reel}: {message}"));
    };
    // Missing and unreadable files are reported with every other track file.
    if let Some(mut tf) = dcp.assets.get(&a.id).and_then(|p| TrackFile::open(p).ok()) {
        if !matches!(tf.descriptor(), Descriptor::Immersive { .. }) {
            error(
                "not-immersive",
                format!("AuxData {} is not an immersive audio track file", a.id),
            );
        } else if let (None, Some(fps)) = (tf.key_id(), fps) {
            let last = tf.duration().saturating_sub(1);
            for f in [0, last / 2, last] {
                let problem = match tf.read_frame(f, None) {
                    Ok(data) => match FrameHeader::parse(&data) {
                        Some(h) => h.problem(fps, data.len()),
                        None => Some("it is not an immersive audio frame".into()),
                    },
                    Err(e) => Some(e.to_string()),
                };
                if let Some(p) = problem {
                    error("immersive-frame", format!("immersive audio frame {f}: {p}"));
                    break;
                }
            }
        }
    }
    let Some(sound) = sound else {
        error(
            "immersive-no-sound",
            "immersive audio needs a main sound track in the same reel (ST 429-19)".into(),
        );
        return;
    };
    let Some(mut tf) = dcp
        .assets
        .get(&sound.id)
        .and_then(|p| TrackFile::open(p).ok())
    else {
        return;
    };
    let &Descriptor::Sound {
        channels,
        sample_rate,
        ..
    } = tf.descriptor()
    else {
        return;
    };
    if channels as usize <= sync::CHANNEL {
        error(
            "immersive-no-sync",
            format!(
                "immersive audio needs the sync signal in sound channel 14, and the sound has \
                 {channels} channels"
            ),
        );
        return;
    }
    let (None, Some(fps)) = (tf.key_id(), fps) else {
        return; // can't read encrypted sound without a KDM
    };
    let last = sound.duration.saturating_sub(1);
    for f in [0, last / 2, last].map(|f| f + sound.entry_point) {
        let Ok(pcm) = tf.read_frame(f, None) else {
            return;
        };
        match SyncUnit::read(&pcm, channels as usize, sample_rate) {
            None => error(
                "immersive-no-sync",
                format!("sound channel 14 has no sync signal at frame {f} (ST 429-19)"),
            ),
            Some(s) if !s.matches(tf.asset_id(), f, fps) => error(
                "immersive-wrong-sync",
                format!(
                    "the sync signal at frame {f} is that of another sound file or position (ST \
                     430-12): the immersive audio may play out of sync"
                ),
            ),
            Some(_) => continue,
        }
        return;
    }
}

fn check_pictures(
    r: &mut Report,
    dcp: &Dcp,
    p: &crate::cpl::PictureAsset,
    reel: usize,
    options: &Options,
) {
    let Some(path) = dcp.assets.get(&p.asset.id) else {
        return;
    };
    let Ok(mut tf) = TrackFile::open(path) else {
        return;
    };
    let Descriptor::Picture {
        width,
        height,
        rsiz,
    } = tf.descriptor().clone()
    else {
        r.push(
            Severity::Error,
            "not-picture",
            format!(
                "reel {reel}: MainPicture {} is not a picture track",
                name(path)
            ),
        );
        return;
    };
    if (width, height) != p.screen_aspect && !matches!((width, height), (2048, 1080) | (4096, 2160))
    {
        r.push(
            Severity::Info,
            "screen-aspect",
            format!(
                "reel {reel}: ScreenAspectRatio {:?} for a {width}×{height} picture",
                p.screen_aspect
            ),
        );
    }
    if dcp.standard == crate::Standard::Smpte && !BV21_SIZES.contains(&(width, height)) {
        r.push(
            Severity::Error,
            "picture-size",
            format!(
                "reel {reel}: {width}×{height} is not a Bv2.1 picture size (1998×1080, 2048×858, 2048×1080, 3996×2160, 4096×1716, 4096×2160)"
            ),
        );
    }
    if tf.key_id().is_some() || options.j2k_frames_per_reel == 0 {
        return; // can't inspect encrypted frames without a KDM
    }
    let profile = if rsiz == 4 {
        Profile::Cinema4K
    } else {
        Profile::Cinema2K
    };
    let fps = FrameRate::new(p.asset.edit_rate.0 / p.asset.edit_rate.1.max(1))
        .unwrap_or(FrameRate::FPS_24);
    let params = J2kParams {
        profile,
        bitrate_mbps: kdcp_j2k::MAX_BITRATE_MBPS,
        frame_rate: fps,
        allow_higher_bitrate: false,
        quality: kdcp_j2k::Quality::Maximum,
        viewing_distance: None,
    };
    // With the opt-in, check structure against the higher cap and report size over DCI separately.
    let checked = if options.allow_higher_bitrate {
        J2kParams {
            bitrate_mbps: kdcp_j2k::MAX_HIGHER_BITRATE_MBPS,
            allow_higher_bitrate: true,
            ..params
        }
    } else {
        params
    };
    let n = tf.duration();
    let samples: Vec<u64> = match options.j2k_frames_per_reel {
        1 => vec![0],
        k => (0..k as u64)
            .map(|i| i * (n.saturating_sub(1)) / (k as u64 - 1))
            .collect(),
    };
    for f in samples {
        match tf.read_frame(f, None) {
            Ok(cs) => match parse_j2k(&cs) {
                Ok(info) => {
                    for v in dci_violations(&info, &checked) {
                        r.push(
                            Severity::Error,
                            "j2k-profile",
                            format!("{} frame {f}: {v}", name(path)),
                        );
                    }
                    let guard = if profile == Profile::Cinema4K { 2 } else { 1 };
                    if dcp.standard == crate::Standard::Smpte
                        && info.guard_bits != guard
                        && !r.findings.iter().any(|x| x.code == "j2k-guard-bits")
                    {
                        r.push(
                            Severity::Warning,
                            "j2k-guard-bits",
                            format!(
                                "{} frame {f}: {} guard bit(s) (Bv2.1 wants {guard}); it plays, but verifiers report it",
                                name(path),
                                info.guard_bits
                            ),
                        );
                    }
                    if options.allow_higher_bitrate && cs.len() > params.max_codestream_bytes() {
                        r.push(
                            Severity::Warning,
                            "j2k-over-dci",
                            format!(
                                "{} frame {f}: {} bytes is over the DCI limit of {} (higher bit rates are on): servers and verifiers may refuse this DCP",
                                name(path),
                                cs.len(),
                                params.max_codestream_bytes()
                            ),
                        );
                    }
                }
                Err(e) => r.push(
                    Severity::Error,
                    "bad-j2k",
                    format!("{} frame {f}: {e}", name(path)),
                ),
            },
            Err(e) => r.push(
                Severity::Error,
                "bad-frame",
                format!("{} frame {f}: {e}", name(path)),
            ),
        }
    }
}

fn name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod sound_position_tests {
    use super::sound_position_problems;

    #[test]
    fn rear_surrounds_belong_on_channels_11_and_12() {
        assert!(sound_position_problems("51/L,R,C,LFE,Ls,Rs,HI,VIN,-,-,-,-,-,-,-,-").is_empty());
        assert!(
            sound_position_problems("71/L,R,C,LFE,Lss,Rss,HI,VIN,-,-,Lrs,Rrs,-,-,-,-").is_empty()
        );
        let p = sound_position_problems("71/L,R,C,LFE,Lss,Rss,HI,VIN,Lrs,Rrs,-,-,-,-,-,-");
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].contains("Lrs on channel 9"), "{p:?}");
        assert!(sound_position_problems("").is_empty());
    }
}
