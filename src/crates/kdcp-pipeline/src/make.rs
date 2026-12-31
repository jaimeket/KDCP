//! `make_dcp`: checks the film, encodes picture and sound per reel, writes the CPL (markers,
//! MCA sound configuration, metadata), PKL, ASSETMAP and VOLINDEX, signs, and verifies.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use kdcp_core::{RandomIds, Timestamp, Uuid};
use kdcp_crypto::Signer;
use kdcp_dcp::cpl::{
    CompositionMetadata, ContentKind, Cpl, Marker, PictureAsset, Rating, Reel, ReelAsset,
    ReelMarkers,
};
use kdcp_dcp::{PackageOptions, Standard, TrackFileEntry, write_package};
use kdcp_j2k::{EncoderKind, J2kParams};
use kdcp_mxf::ContentKey;
use kdcp_project::keys::{KeyEntry, KeyStore};
use kdcp_project::playlist::Playlist;
use kdcp_project::{Film, Resolution};

use crate::audio::{mca_for, write_sound};
use crate::cache::FrameCache;
use crate::video::{VideoJob, write_picture};
use crate::{CancelToken, Progress, Stage};

pub struct MakeOptions<'a> {
    /// The project folder: the default output parent, the frame cache and `keys.kdcp` live
    /// here. `None` disables the cache and needs `output`.
    pub project_dir: Option<PathBuf>,
    /// Output folder; default `<project>/<DCP name>` (or `film.output`).
    pub output: Option<PathBuf>,
    /// Encode threads; default: all cores.
    pub threads: Option<usize>,
    /// What prepares the picture for the encoder.
    pub front_end: crate::FrontEnd,
    /// Signs the CPL and PKL when `film.dcp.signed` is on.
    pub signer: Option<&'a Signer>,
    /// Replace the DCP files in an existing output folder.
    pub overwrite: bool,
    /// Run the verifier at the end (hashes, structure, signatures, J2K profile).
    pub verify: bool,
    pub cancel: CancelToken,
    pub progress: Option<&'a (dyn Fn(Progress) + Sync)>,
}

impl Default for MakeOptions<'_> {
    fn default() -> Self {
        MakeOptions {
            project_dir: None,
            output: None,
            threads: None,
            front_end: Default::default(),
            signer: None,
            overwrite: false,
            verify: true,
            cancel: CancelToken::new(),
            progress: None,
        }
    }
}

#[derive(Debug)]
pub struct MadeDcp {
    pub dir: PathBuf,
    pub name: String,
    pub cpl_id: Uuid,
    pub frames: u64,
    pub reels: usize,
    /// Frames encoded in this run, and frames reused from the cache.
    pub encoded: u64,
    pub cached: u64,
    /// Frames of JPEG2000 content copied without encoding.
    pub copied: u64,
    /// Achieved picture bit rate in Mbit/s: mean over the timeline and the largest frame
    /// (0 for a version file, which has no picture of its own).
    pub picture_mean_mbps: f64,
    pub picture_peak_mbps: f64,
    pub elapsed: Duration,
    pub report: Option<kdcp_dcp::verify::Report>,
    /// Problems worth showing the user that didn't stop the make (damaged or silent sound).
    pub warnings: Vec<String>,
    /// Seconds of source sound that couldn't be decoded and are silent in the DCP.
    pub concealed_audio_seconds: f64,
}

pub fn make_dcp(film: &Film, opts: &MakeOptions) -> anyhow::Result<MadeDcp> {
    let start = Instant::now();
    let noop = |_: Progress| {};
    let progress: &(dyn Fn(Progress) + Sync) = opts.progress.unwrap_or(&noop);

    if film.is_imf() {
        return crate::imf::make_imf(film, opts);
    }
    if film.reference.is_some() {
        return crate::vf::make_vf(film, opts);
    }

    // 1. Checks.
    if let Some(c) = film.content.iter().find(|c| c.examined.is_none()) {
        bail!("{} has not been examined", c.path.display());
    }
    crate::audio::check_audio_streams(film)?;
    let max_bandwidth = film.dcp.max_bandwidth_mbps();
    if film.dcp.bandwidth_mbps == 0 || film.dcp.bandwidth_mbps > max_bandwidth {
        bail!(
            "JPEG2000 bandwidth must be 1–{max_bandwidth} Mbit/s{}",
            if film.dcp.higher_bitrates {
                ""
            } else {
                " (set dcp.higher_bitrates=true to go above the DCI limit, up to 500)"
            }
        );
    }
    if film.dcp.higher_bitrates && film.dcp.encoder != "native" {
        bail!(
            "higher bit rates need the KDCP encoder (the {} encoder stops at {} Mbit/s)",
            film.dcp.encoder,
            kdcp_project::DCI_MAX_MBPS
        );
    }
    if film.dcp.visual_weighting.distance().is_some() && film.dcp.encoder != "native" {
        bail!(
            "visual weighting needs the KDCP encoder, not {}",
            film.dcp.encoder
        );
    }
    if film.dcp.standard == Standard::Smpte
        && !film.dcp.compat.wild_audio
        && film.audio.channels != 6
    {
        bail!("compat.wild_audio=false writes the 5.1 layout label and needs 6 audio channels");
    }
    // 3D: the timeline, sound and subtitles come from the left eye's view of the film.
    let eyes = film.dcp.three_d.then(|| {
        (
            crate::stereo::eye_film(film, false),
            crate::stereo::eye_film(film, true),
        )
    });
    let pfilm: &Film = eyes.as_ref().map_or(film, |e| &e.0);
    let playlist = Playlist::new(pfilm);
    if let Some((_, r)) = &eyes {
        let right = Playlist::new(r);
        if right.length != playlist.length {
            bail!(
                "the left eye is {} frames and the right eye {}: they must match",
                playlist.length,
                right.length
            );
        }
    }
    if playlist.length == 0 {
        bail!("nothing to make: add content with video or audio");
    }
    let len = playlist.length;
    if film.dcp.content_kind == ContentKind::Feature
        && (film.markers.ffec.is_none() || film.markers.ffmc.is_none())
    {
        bail!(
            "feature DCPs need FFEC and FFMC markers (first frame of end credits / moving \
             credits; Bv2.1). Set them, e.g. `kdcp set <project> markers.ffec=<frame> \
             markers.ffmc=<frame>`, or choose another content kind (dcp.content_kind)"
        );
    }
    for (label, offset) in film.markers.set_markers() {
        if offset >= len {
            bail!("marker {label} at frame {offset} is past the end ({len} frames)");
        }
    }
    let sign_warnings = crate::audio::check_sign_language(film, len)?;
    let fps = playlist.frame_rate;
    let immersive = crate::immersive::check(film, fps, len)?;
    let reels = playlist.reels(film);
    let params = match film.dcp.resolution {
        Resolution::TwoK => J2kParams::cinema_2k(film.dcp.bandwidth_mbps, fps),
        Resolution::FourK => J2kParams::cinema_4k(film.dcp.bandwidth_mbps, fps),
    }
    .with_higher_bitrates(film.dcp.higher_bitrates)
    .with_viewing_distance(film.dcp.visual_weighting.distance())
    .with_quality(match film.dcp.quality {
        kdcp_project::JpegQuality::Standard => kdcp_j2k::Quality::Standard,
        kdcp_project::JpegQuality::High => kdcp_j2k::Quality::High,
        kdcp_project::JpegQuality::Maximum => kdcp_j2k::Quality::Maximum,
    });
    let kind: EncoderKind = film.dcp.encoder.parse().map_err(|e: String| anyhow!(e))?;
    let encoder = kind.create();

    // 2. Output folder.
    let now = Timestamp::now();
    let (y, m, d, ..) = now.to_utc();
    let name = film.dcp_name(&format!("{y:04}{m:02}{d:02}"));
    let dir = opts
        .output
        .clone()
        .or_else(|| film.output.clone())
        .or_else(|| opts.project_dir.as_ref().map(|p| p.join(&name)))
        .context("no output folder (give a project folder or an output path)")?;
    prepare_output(&dir, opts.overwrite)?;

    // 3. Subtitles: burn-in for the picture, tracks written after the sound.
    let texts = crate::text::load(pfilm, &playlist)?;
    let burn = crate::text::BurnIn::new(&texts, &playlist);
    let has_tracks = texts.iter().any(|t| !t.burn_in);
    if has_tracks && film.dcp.standard == Standard::Interop && film.dcp.encrypted {
        bail!("Interop subtitle tracks can't be encrypted: burn the subtitles in, or use SMPTE");
    }

    // 4. Keys (reused from keys.kdcp so existing KDMs keep working).
    let (pic_key, snd_key, sub_key, ia_key) = if film.dcp.encrypted {
        let pd = opts
            .project_dir
            .as_deref()
            .context("encrypted DCPs need a project folder to keep keys.kdcp in")?;
        let mut kinds = vec!["MDIK", "MDAK"];
        if has_tracks {
            kinds.push("MDSK");
        }
        if immersive.is_some() {
            kinds.push(crate::immersive::KEY_TYPE);
        }
        let mut keys = content_keys(pd, &kinds)?.into_iter();
        let (pic, snd) = (keys.next(), keys.next());
        let sub = if has_tracks { keys.next() } else { None };
        (pic, snd, sub, keys.next())
    } else {
        (None, None, None, None)
    };

    // Immersive audio before the long work: every frame is checked as it is copied.
    let immersive_tracks = match &immersive {
        Some(i) => Some(i.write(&reels, &dir, fps, ia_key.clone(), &opts.cancel)?),
        None => None,
    };

    // 4. Picture.
    let cache = FrameCache::new(opts.project_dir.as_deref());
    let threads = opts.threads.unwrap_or_else(|| {
        std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get)
    });
    let picture_job = VideoJob {
        film: pfilm,
        playlist: &playlist,
        reels: &reels,
        dir: &dir,
        cache: &cache,
        encoder: encoder.as_ref(),
        encoder_name: kind.name(),
        params,
        key: pic_key.clone(),
        threads,
        front_end: opts.front_end,
        cancel: &opts.cancel,
        progress,
        burn: burn.as_ref(),
        reencode: film.dcp.reencode,
        imf: None,
    };
    let video = match &eyes {
        None => write_picture(&picture_job)?,
        Some((l, r)) => {
            let (pl, pr) = (Playlist::new(l), Playlist::new(r));
            crate::stereo::write_picture_3d(&crate::stereo::EyeJob {
                left: (l, &pl),
                right: (r, &pr),
                base: picture_job,
                key: pic_key.clone(),
            })?
        }
    };

    // 5. Sound.
    let (sound, sound_stats) = write_sound(
        pfilm,
        &playlist,
        &reels,
        &dir,
        snd_key.clone(),
        &opts.cancel,
        progress,
    )?;
    let (mut warnings, concealed_audio_seconds) =
        crate::audio::sound_warnings(pfilm, &sound_stats)?;
    warnings.extend(sign_warnings);
    warnings.extend(immersive.into_iter().flat_map(|i| i.warnings));

    let text = crate::text::write_tracks(
        pfilm,
        &texts,
        &reels,
        fps,
        &dir,
        sub_key.clone(),
        &name,
        now,
    )?;
    let subtitle_language = text
        .as_ref()
        .and_then(|t| t.first())
        .map(|t| t.language.clone());

    // 6. CPL.
    let edit_rate = (fps.fps(), 1);
    let container = film.container_size();
    let asset = |id, n: u64, key: &Option<ContentKey>| ReelAsset {
        id,
        annotation: None,
        edit_rate,
        intrinsic_duration: n,
        entry_point: 0,
        duration: n,
        key_id: key.as_ref().map(|k| k.id),
        hash: None,
    };
    // FFOC at offset 1 of the first reel and LFOC on the last frame (as DCP-o-matic and
    // libdcp do), unless the user set them; then every other marker the user set.
    let mut markers: Vec<(&str, u64)> = vec![
        ("FFOC", film.markers.ffoc.unwrap_or(1.min(len - 1))),
        ("LFOC", film.markers.lfoc.unwrap_or(len - 1)),
    ];
    markers.extend(
        film.markers
            .set_markers()
            .into_iter()
            .filter(|(l, _)| *l != "FFOC" && *l != "LFOC"),
    );
    let cpl_reels: Vec<Reel> = reels
        .iter()
        .enumerate()
        .zip(video.reels.iter().zip(&sound))
        .map(|((ri, range), (pic, snd))| {
            let n = range.end - range.start;
            let mut reel_markers: Vec<Marker> = markers
                .iter()
                .filter(|(_, o)| range.contains(o))
                .map(|(l, o)| Marker {
                    label: (*l).into(),
                    offset: o - range.start,
                })
                .collect();
            reel_markers.sort_by_key(|m| m.offset);
            Reel {
                id: Uuid::new_v4(),
                picture: Some(PictureAsset {
                    asset: asset(pic.id, pic.frames, &pic_key),
                    frame_rate: edit_rate,
                    screen_aspect: container,
                    stereo: film.dcp.three_d,
                }),
                sound: Some(asset(snd.id, n, &snd_key)),
                subtitle: text.as_ref().map(|t| asset(t[ri].id, n, &sub_key)),
                subtitle_language: text.as_ref().map(|t| t[ri].language.clone()),
                markers: (!reel_markers.is_empty()).then(|| ReelMarkers {
                    id: Uuid::new_v4(),
                    markers: reel_markers,
                }),
                immersive: immersive_tracks
                    .as_ref()
                    .map(|t| asset(t[ri].0, n, &ia_key)),
            }
        })
        .collect();
    let mca = mca_for(film);
    let md = &film.metadata;
    let mut cpl = Cpl {
        id: Uuid::new_v4(),
        annotation: Some(name.clone()),
        issue_date: now,
        issuer: md.issuer.clone(),
        creator: md.creator.clone(),
        content_title: name.clone(),
        content_kind: film.dcp.content_kind,
        content_version_id: format!("urn:uuid:{}", Uuid::new_v4()),
        content_version_label: format!("{name}_{y:04}-{m:02}-{d:02}"),
        ratings: md
            .ratings
            .iter()
            .map(|r| Rating {
                agency: r.agency.clone(),
                label: r.label.clone(),
            })
            .collect(),
        reels: cpl_reels,
        // The Bv2.1 metadata describes the MCA labels, so a wild-audio DCP has none.
        metadata: film.dcp.compat.wild_audio.then(|| CompositionMetadata {
            id: Uuid::new_v4(),
            full_title: film.name.clone(),
            title_language: film.audio.language.clone(),
            release_territory: md.release_territory.clone(),
            version_number: md.version_number,
            chain: md.chain.clone(),
            distributor: md.distributor.clone(),
            facility: md.facility.clone(),
            main_sound_configuration: mca.soundfield.cpl_configuration(&mca.channels),
            main_sound_sample_rate: film.audio.sample_rate,
            stored_area: container,
            active_area: container,
            subtitle_languages: subtitle_language.into_iter().collect(),
            sign_language: film.sign_language.as_ref().map(|s| s.language.clone()),
        }),
    };
    let tracks: Vec<TrackFileEntry> = video
        .reels
        .iter()
        .map(|p| TrackFileEntry {
            id: p.id,
            file_name: p.file_name.clone(),
        })
        .chain(sound.iter().map(|s| TrackFileEntry {
            id: s.id,
            file_name: s.file_name.clone(),
        }))
        .chain(
            text.iter()
                .flatten()
                .flat_map(|t| {
                    std::iter::once((t.id, t.file_name.clone())).chain(t.extra.iter().cloned())
                })
                .chain(immersive_tracks.iter().flatten().cloned())
                .map(|(id, file_name)| TrackFileEntry { id, file_name }),
        )
        .collect();

    // 7. Package (hash, sign).
    let total_bytes: u64 = tracks
        .iter()
        .filter_map(|t| std::fs::metadata(dir.join(&t.file_name)).ok())
        .map(|m| m.len())
        .sum();
    let signer = if film.dcp.signed { opts.signer } else { None };
    write_package(
        &dir,
        &mut cpl,
        &tracks,
        &PackageOptions {
            standard: film.dcp.standard,
            signer,
            issuer: md.issuer.clone(),
            creator: md.creator.clone(),
            annotation: name.clone(),
            issue_date: now,
            ids: &RandomIds,
            annotation_text: annotation_text(film),
        },
        |done| {
            progress(Progress {
                stage: Stage::Hashing,
                done,
                total: total_bytes,
                fps: None,
            })
        },
    )?;

    // 8. Verify.
    let report = opts.verify.then(|| {
        progress(Progress {
            stage: Stage::Verifying,
            done: 0,
            total: 1,
            fps: None,
        });
        // The hashes were just computed from these files; re-hashing would only double the
        // I/O. Structure, signatures and J2K profile are checked.
        kdcp_dcp::verify::verify(
            &dir,
            &kdcp_dcp::verify::Options {
                check_hashes: false,
                allow_higher_bitrate: film.dcp.higher_bitrates,
                ..Default::default()
            },
        )
    });

    Ok(MadeDcp {
        dir,
        name,
        cpl_id: cpl.id,
        frames: len,
        reels: reels.len(),
        encoded: video.encoded,
        picture_mean_mbps: mbps(video.bytes, len, fps.fps() as f64),
        picture_peak_mbps: mbps(video.peak_frame_bytes, 1, fps.fps() as f64),
        cached: video.cached,
        copied: video.copied,
        elapsed: start.elapsed(),
        report,
        warnings,
        concealed_audio_seconds,
    })
}

/// Whether the CPL, PKL and ASSETMAP carry `AnnotationText` (the Interop compatibility switch).
pub(crate) fn annotation_text(film: &Film) -> bool {
    film.dcp.standard != Standard::Interop || film.dcp.compat.interop_annotation_text
}

/// DCP files KDCP writes (removed from an existing output folder when overwriting).
fn is_dcp_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".mxf") || lower.ends_with(".xml") || lower == "assetmap" || lower == "volindex"
}

pub(crate) fn prepare_output(dir: &Path, overwrite: bool) -> anyhow::Result<()> {
    if dir.exists() {
        let entries: Vec<PathBuf> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        if !entries.is_empty() {
            if !overwrite {
                bail!(
                    "{} already exists and isn't empty (use --force to replace the DCP in it)",
                    dir.display()
                );
            }
            for p in entries {
                let dcp = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_dcp_file);
                if dcp && p.is_file() {
                    std::fs::remove_file(&p).with_context(|| format!("{}", p.display()))?;
                }
            }
        }
    }
    std::fs::create_dir_all(dir).with_context(|| format!("{}", dir.display()))
}

/// The film's content keys of each kind (`MDIK` picture, `MDAK` sound, `MDSK` subtitles, `MDEK`
/// immersive audio), from `keys.kdcp`, generating and saving any that are missing.
pub(crate) fn content_keys(project_dir: &Path, kinds: &[&str]) -> anyhow::Result<Vec<ContentKey>> {
    let mut store = KeyStore::load(project_dir)?;
    let mut changed = false;
    let mut get = |kind: &str| -> anyhow::Result<ContentKey> {
        if let Some(e) = store.of_kind(kind) {
            return parse_key(e);
        }
        let k = ContentKey::generate();
        store.keys.push(KeyEntry {
            id: k.id,
            key: k.key.iter().map(|b| format!("{b:02x}")).collect(),
            kind: kind.into(),
        });
        changed = true;
        Ok(k)
    };
    let keys = kinds
        .iter()
        .map(|k| get(k))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if changed {
        store.save(project_dir)?;
    }
    Ok(keys)
}

fn parse_key(e: &KeyEntry) -> anyhow::Result<ContentKey> {
    let bytes: Vec<u8> = (0..e.key.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(e.key.get(i..i + 2).unwrap_or("zz"), 16))
        .collect::<Result<_, _>>()
        .map_err(|_| anyhow!("keys.kdcp: key {} is not hex", e.id))?;
    let key: [u8; 16] = bytes
        .try_into()
        .map_err(|_| anyhow!("keys.kdcp: key {} is not 16 bytes", e.id))?;
    Ok(ContentKey { id: e.id, key })
}

/// Bit rate in Mbit/s of `bytes` spread over `frames` frames at `fps`.
pub(crate) fn mbps(bytes: u64, frames: u64, fps: f64) -> f64 {
    bytes as f64 * 8.0 * fps / frames.max(1) as f64 / 1e6
}

#[cfg(test)]
mod mbps_tests {
    use super::mbps;

    #[test]
    fn bit_rate_of_a_frame_budget() {
        // 1,302,083 bytes per frame at 24 fps is the DCI limit, 250 Mbit/s.
        assert!((mbps(1_302_083, 1, 24.0) - 250.0).abs() < 0.001);
        // The mean over 10 frames of 500,000 bytes at 25 fps.
        assert!((mbps(5_000_000, 10, 25.0) - 100.0).abs() < 0.001);
        assert_eq!(mbps(0, 0, 24.0), 0.0, "no frames: no division by zero");
    }
}
