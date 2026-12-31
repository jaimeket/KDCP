//! Version files (plan Phase 7 "VF/OV"): a DCP whose CPL refers to the picture (and, unless
//! replaced, sound) assets of an original-version DCP. Only new content is written: dubbed
//! sound and/or subtitle tracks. The OV folder is left untouched; players merge both folders
//! (the Player's "Add VF…").

use std::time::Instant;

use anyhow::{Context, anyhow, bail};
use kdcp_core::{FrameRate, RandomIds, Timestamp, Uuid};
use kdcp_dcp::cpl::{Cpl, Reel, ReelAsset};
use kdcp_dcp::reader::Dcp;
use kdcp_dcp::{PackageOptions, TrackFileEntry, write_package};
use kdcp_project::Film;
use kdcp_project::playlist::Playlist;

use crate::audio::write_sound;
use crate::make::{MadeDcp, MakeOptions, content_keys, prepare_output};
use crate::{Progress, Stage};

pub(crate) fn make_vf(film: &Film, opts: &MakeOptions) -> anyhow::Result<MadeDcp> {
    let start = Instant::now();
    let noop = |_: Progress| {};
    let progress: &(dyn Fn(Progress) + Sync) = opts.progress.unwrap_or(&noop);
    let reference = film.reference.as_ref().context("not a VF")?;
    if film.content.iter().any(|c| c.examined.is_none()) {
        bail!("add and examine the content first");
    }

    // The OV.
    let ov = Dcp::open(&reference.path)
        .with_context(|| format!("opening the OV {}", reference.path.display()))?;
    let ov_cpl = match reference.cpl {
        Some(id) => ov.cpls.iter().find(|c| c.cpl.id == id),
        None => ov.cpls.first(),
    }
    .context("the OV has no such composition")?
    .cpl
    .clone();
    let fps_n = ov_cpl
        .reels
        .iter()
        .find_map(|r| r.picture.as_ref())
        .map(|p| p.frame_rate.0)
        .context("the OV has no picture")?;
    let fps = FrameRate::new(fps_n).map_err(|e| anyhow!("{e}"))?;
    let reels: Vec<std::ops::Range<u64>> = ov_cpl
        .reels
        .iter()
        .scan(0u64, |at, r| {
            let range = *at..*at + r.duration();
            *at = range.end;
            Some(range)
        })
        .collect();
    let len = reels.last().map_or(0, |r| r.end);

    // New content is laid out on the OV's timeline at its frame rate.
    let mut film = film.clone();
    film.dcp.frame_rate = Some(fps);
    film.isdcf.package = "VF".into();
    film.dcp.standard = ov.standard;
    let playlist = Playlist::new(&film);
    let new_audio = playlist.pieces.iter().any(|p| p.has_audio);

    let now = Timestamp::now();
    let (y, m, d, ..) = now.to_utc();
    let name = film.dcp_name(&format!("{y:04}{m:02}{d:02}"));
    let dir = opts
        .output
        .clone()
        .or_else(|| film.output.clone())
        .or_else(|| opts.project_dir.as_ref().map(|p| p.join(&name)))
        .context("no output folder (give a project folder or an output path)")?;
    if dir == reference.path {
        bail!("the VF can't be written into the OV's folder");
    }
    prepare_output(&dir, opts.overwrite)?;

    // New sound and subtitles.
    let texts = crate::text::load(&film, &playlist)?;
    if texts.iter().any(|t| t.burn_in) {
        bail!("a VF can't burn subtitles into the picture: turn burn-in off");
    }
    // An encrypted VF encrypts only what it adds, with its own keys (in keys.kdcp). The OV's
    // assets keep the OV's keys, so a cinema needs the OV's KDM as well as the VF's.
    if film.dcp.encrypted
        && ov.standard == kdcp_dcp::Standard::Interop
        && texts.iter().any(|t| !t.burn_in)
    {
        bail!("Interop subtitle tracks can't be encrypted: use SMPTE");
    }
    // Immersive audio is only of use with a sound file that has its sync signal.
    if film.immersive_audio.is_some() && !new_audio {
        bail!(
            "immersive audio needs its sync signal in the sound track, so a VF with it needs its own \
             sound: add the film's sound to this project"
        );
    }
    let immersive = crate::immersive::check(&film, fps, len)?;
    let (snd_key, sub_key, ia_key) = if film.dcp.encrypted {
        let pd = opts
            .project_dir
            .as_deref()
            .context("encrypted DCPs need a project folder to keep keys.kdcp in")?;
        let mut kinds = Vec::new();
        if new_audio {
            kinds.push("MDAK");
        }
        if texts.iter().any(|t| !t.burn_in) {
            kinds.push("MDSK");
        }
        if immersive.is_some() {
            kinds.push(crate::immersive::KEY_TYPE);
        }
        let keys = content_keys(pd, &kinds)?;
        let key = |kind| {
            let i = kinds.iter().position(|k| *k == kind)?;
            keys.get(i).cloned()
        };
        (key("MDAK"), key("MDSK"), key(crate::immersive::KEY_TYPE))
    } else {
        (None, None, None)
    };
    crate::audio::check_audio_streams(&film)?;
    if film.sign_language.is_some() && !new_audio {
        bail!(
            "sign language video goes into the sound track, so a VF with one needs its own sound: \
             add the film's sound to this project"
        );
    }
    let sign_warnings = crate::audio::check_sign_language(&film, len)?;
    let immersive_tracks = match &immersive {
        Some(i) => Some(i.write(&reels, &dir, fps, ia_key.clone(), &opts.cancel)?),
        None => None,
    };
    let sound = if new_audio {
        Some(write_sound(
            &film,
            &playlist,
            &reels,
            &dir,
            snd_key.clone(),
            &opts.cancel,
            &|p| progress(p),
        )?)
    } else {
        None
    };
    let (mut warnings, concealed_audio_seconds) = match &sound {
        Some((_, stats)) => {
            let (mut w, concealed) = crate::audio::sound_warnings(&film, stats)?;
            w.extend(sign_warnings);
            (w, concealed)
        }
        None => (Vec::new(), 0.0),
    };
    warnings.extend(immersive.into_iter().flat_map(|i| i.warnings));
    if sound.is_some()
        && immersive_tracks.is_none()
        && ov_cpl.reels.iter().any(|r| r.immersive.is_some())
    {
        warnings.push(
            "the VF has its own sound, so it leaves out the OV's immersive audio (another mix): \
             add this version's immersive audio if there is one"
                .into(),
        );
    }
    let sound = sound.map(|(reels, _)| reels);
    let text = crate::text::write_tracks(
        &film,
        &texts,
        &reels,
        fps,
        &dir,
        sub_key.clone(),
        &name,
        now,
    )?;

    // CPL: the OV's picture, markers and (maybe) sound; our new assets.
    let asset = |id, n: u64, key: &Option<kdcp_mxf::ContentKey>| ReelAsset {
        id,
        annotation: None,
        edit_rate: (fps_n, 1),
        intrinsic_duration: n,
        entry_point: 0,
        duration: n,
        key_id: key.as_ref().map(|k| k.id),
        hash: None,
    };
    let language = text
        .as_ref()
        .and_then(|t| t.first())
        .map(|t| t.language.clone());
    let cpl_reels: Vec<Reel> = ov_cpl
        .reels
        .iter()
        .enumerate()
        .map(|(ri, r)| {
            let n = r.duration();
            Reel {
                id: Uuid::new_v4(),
                picture: r.picture.clone(),
                sound: match &sound {
                    Some(s) => Some(asset(s[ri].id, n, &snd_key)),
                    None => r.sound.clone(),
                },
                subtitle: match &text {
                    Some(t) => Some(asset(t[ri].id, n, &sub_key)),
                    None => r.subtitle.clone(),
                },
                subtitle_language: match &text {
                    Some(t) => Some(t[ri].language.clone()),
                    None => r.subtitle_language.clone(),
                },
                markers: r.markers.as_ref().map(|mk| kdcp_dcp::cpl::ReelMarkers {
                    id: Uuid::new_v4(),
                    markers: mk.markers.clone(),
                }),
                immersive: match (&immersive_tracks, &sound) {
                    (Some(t), _) => Some(asset(t[ri].0, n, &ia_key)),
                    (None, Some(_)) => None,
                    (None, None) => r.immersive.clone(),
                },
            }
        })
        .collect();
    let md = &film.metadata;
    let mut cpl = Cpl {
        id: Uuid::new_v4(),
        annotation: Some(name.clone()),
        issue_date: now,
        issuer: md.issuer.clone(),
        creator: md.creator.clone(),
        content_title: name.clone(),
        content_kind: ov_cpl.content_kind,
        content_version_id: format!("urn:uuid:{}", Uuid::new_v4()),
        content_version_label: format!("{name}_{y:04}-{m:02}-{d:02}"),
        ratings: ov_cpl.ratings.clone(),
        reels: cpl_reels,
        metadata: ov_cpl.metadata.clone().map(|mut meta| {
            meta.id = Uuid::new_v4();
            meta.version_number = md.version_number.max(meta.version_number);
            if sound.is_some() {
                let mca = crate::audio::mca_for(&film);
                meta.main_sound_configuration = mca.soundfield.cpl_configuration(&mca.channels);
                meta.main_sound_sample_rate = film.audio.sample_rate;
                meta.sign_language = film.sign_language.as_ref().map(|s| s.language.clone());
            }
            if let Some(l) = &language {
                meta.subtitle_languages = vec![l.clone()];
            }
            meta
        }),
    };
    let tracks: Vec<TrackFileEntry> = sound
        .iter()
        .flatten()
        .map(|s| TrackFileEntry {
            id: s.id,
            file_name: s.file_name.clone(),
        })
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
            standard: ov.standard,
            signer,
            issuer: md.issuer.clone(),
            creator: md.creator.clone(),
            annotation: name.clone(),
            issue_date: now,
            ids: &RandomIds,
            annotation_text: crate::make::annotation_text(&film),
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
    Ok(MadeDcp {
        dir,
        name,
        cpl_id: cpl.id,
        frames: len,
        reels: reels.len(),
        encoded: 0,
        cached: 0,
        copied: 0,
        picture_mean_mbps: 0.0,
        picture_peak_mbps: 0.0,
        elapsed: start.elapsed(),
        // A VF alone is incomplete by design; verify it together with its OV (Player).
        report: None,
        warnings,
        concealed_audio_seconds,
    })
}
