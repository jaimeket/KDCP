//! Merging compositions (plan "Merge CPLs"): a new CPL whose reels are the reels of several
//! compositions in order, over the same track files. Nothing is decoded, so encrypted DCPs
//! merge without their keys or KDMs, and each source's KDMs keep working for its own reels.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use kdcp_core::{RandomIds, Timestamp, Uuid};
use kdcp_crypto::Signer;
use kdcp_dcp::cpl::{Marker, ReelMarkers};
use kdcp_dcp::reader::Dcp;
use kdcp_dcp::{PackageOptions, TrackFileEntry, write_package};

use crate::edit::{composition_files, link_files};
use crate::make::prepare_output;

#[derive(Clone, Debug, Default)]
pub struct MergeOptions {
    /// ContentTitleText of the merged composition; default: the first one's.
    pub title: Option<String>,
    /// Copy the track files instead of hard-linking them.
    pub copy: bool,
    /// Replace the DCP files in an existing output folder.
    pub overwrite: bool,
    /// Run the verifier on the result.
    pub verify: bool,
}

pub struct MergedDcp {
    pub dir: PathBuf,
    pub cpl_id: Uuid,
    pub frames: u64,
    pub reels: usize,
    /// Things that make the result unusual but not wrong (differing sound layouts, reels with
    /// and without subtitles).
    pub warnings: Vec<String>,
    pub report: Option<kdcp_dcp::verify::Report>,
}

/// Writes a new DCP in `out` from the compositions `sources` (a DCP folder and the index of
/// one of its CPLs), in that order.
pub fn merge_dcps(
    sources: &[(PathBuf, usize)],
    out: &Path,
    opts: &MergeOptions,
    signer: Option<&Signer>,
) -> anyhow::Result<MergedDcp> {
    if sources.len() < 2 {
        bail!("merging needs at least two compositions");
    }
    let dcps: Vec<Dcp> = sources
        .iter()
        .map(|(p, _)| Dcp::open(p).with_context(|| p.display().to_string()))
        .collect::<anyhow::Result<_>>()?;
    for ((src, _), _) in sources.iter().zip(&dcps) {
        if out == src {
            bail!("write the merged DCP to a new folder");
        }
    }
    let mut cpls = Vec::new();
    for ((src, i), dcp) in sources.iter().zip(&dcps) {
        let c = dcp
            .cpls
            .get(*i)
            .with_context(|| format!("{} has no composition #{i}", src.display()))?;
        crate::edit::check_tracks_kept(c).with_context(|| src.display().to_string())?;
        cpls.push(c.cpl.clone());
    }
    let standard = dcps[0].standard;
    if let Some(((src, _), _)) = sources
        .iter()
        .zip(&dcps)
        .find(|(_, d)| d.standard != standard)
    {
        bail!(
            "{} is {:?} but the first DCP is {standard:?}: merge compositions of one standard",
            src.display(),
            dcps.iter()
                .find(|d| d.standard != standard)
                .map(|d| d.standard)
        );
    }
    let rate_of = |c: &kdcp_dcp::cpl::Cpl| {
        c.reels
            .iter()
            .find_map(|r| r.picture.as_ref().map(|p| p.asset.edit_rate))
    };
    let rate = rate_of(&cpls[0]).context("the first composition has no picture")?;
    for (c, (src, _)) in cpls.iter().zip(sources) {
        match rate_of(c) {
            Some(r) if r == rate => {}
            Some(r) => bail!(
                "{} runs at {}/{} fps and the first composition at {}/{}: frame rates must match",
                src.display(),
                r.0,
                r.1,
                rate.0,
                rate.1
            ),
            None => bail!("{} has no picture", src.display()),
        }
    }

    let mut warnings = Vec::new();
    let first_md = cpls[0].metadata.clone();
    for (c, (src, _)) in cpls.iter().zip(sources).skip(1) {
        if let (Some(a), Some(b)) = (&first_md, &c.metadata)
            && (a.main_sound_configuration != b.main_sound_configuration
                || a.main_sound_sample_rate != b.main_sound_sample_rate)
        {
            warnings.push(format!(
                "{} has sound {} at {} Hz, the first composition {} at {} Hz",
                src.display(),
                b.main_sound_configuration,
                b.main_sound_sample_rate,
                a.main_sound_configuration,
                a.main_sound_sample_rate
            ));
        }
    }

    // The merged composition: the first one's identity and metadata, everyone's reels.
    let now = Timestamp::now();
    let mut merged = cpls[0].clone();
    merged.id = Uuid::new_v4();
    merged.issue_date = now;
    if let Some(m) = &mut merged.metadata {
        m.id = Uuid::new_v4();
    }
    merged.reels = Vec::new();
    // A marker label may appear once in a composition: keep the first of each, and write FFOC
    // and LFOC afresh (first and last frame of the whole).
    let mut seen: Vec<String> = vec!["FFOC".into(), "LFOC".into()];
    for c in &cpls {
        for mut reel in c.reels.iter().cloned() {
            if let Some(mk) = &mut reel.markers {
                mk.markers.retain(|m| {
                    if seen.contains(&m.label) {
                        false
                    } else {
                        seen.push(m.label.clone());
                        true
                    }
                });
            }
            merged.reels.push(reel);
        }
    }
    let total: u64 = merged.reels.iter().map(|r| r.duration()).sum();
    if let Some(title) = &opts.title {
        merged.content_title = title.clone();
        if let Some(m) = &mut merged.metadata {
            m.full_title = title.clone();
        }
    }
    merged.annotation = Some(merged.content_title.clone());
    let n = merged.reels.len();
    for (ri, reel) in merged.reels.iter_mut().enumerate() {
        let mk = reel.markers.get_or_insert_with(|| ReelMarkers {
            id: Uuid::new_v4(),
            markers: Vec::new(),
        });
        mk.id = Uuid::new_v4();
        if ri == 0 {
            mk.markers.push(Marker {
                label: "FFOC".into(),
                offset: 1.min(reel.picture.as_ref().map_or(1, |p| p.asset.duration) - 1),
            });
        }
        if ri == n - 1 {
            mk.markers.push(Marker {
                label: "LFOC".into(),
                offset: reel.picture.as_ref().map_or(1, |p| p.asset.duration) - 1,
            });
        }
        mk.markers.sort_by_key(|m| m.offset);
    }
    let aspects: Vec<(u32, u32)> = merged
        .reels
        .iter()
        .filter_map(|r| r.picture.as_ref().map(|p| p.screen_aspect))
        .collect();
    if aspects.iter().any(|a| *a != aspects[0]) {
        warnings.push(
            "reels have different picture sizes (mixed 2K/4K or containers); the composition \
             metadata describes the first"
                .into(),
        );
    }
    let stereo = merged
        .reels
        .iter()
        .filter(|r| r.picture.as_ref().is_some_and(|p| p.stereo))
        .count();
    if stereo != 0 && stereo != n {
        warnings.push(format!(
            "{stereo} of {n} reels are 3D: the playback server must switch between 2D and 3D"
        ));
    }
    let with_subs = merged.reels.iter().filter(|r| r.subtitle.is_some()).count();
    if with_subs != 0 && with_subs != n {
        warnings.push(format!(
            "{with_subs} of {n} reels have a subtitle track (Bv2.1 wants all or none)"
        ));
    }

    let immersive = merged
        .reels
        .iter()
        .filter(|r| r.immersive.is_some())
        .count();
    if immersive != 0 && immersive != n {
        warnings.push(format!(
            "{immersive} of {n} reels have immersive audio (ST 429-19 wants it in every reel)"
        ));
    }

    // Track files.
    prepare_output(out, opts.overwrite)?;
    let mut tracks: Vec<TrackFileEntry> = Vec::new();
    for ((src, _), (dcp, cpl)) in sources.iter().zip(dcps.iter().zip(&cpls)) {
        let files = composition_files(dcp, cpl, src);
        link_files(src, out, &files, opts.copy)?;
        for (id, rel) in files {
            if !tracks.iter().any(|t| t.id == id) {
                tracks.push(TrackFileEntry {
                    id,
                    file_name: rel.to_string_lossy().replace('\\', "/"),
                });
            }
        }
    }
    let (issuer, creator, annotation) = (
        merged.issuer.clone(),
        merged.creator.clone(),
        merged.content_title.clone(),
    );
    write_package(
        out,
        &mut merged,
        &tracks,
        &PackageOptions {
            standard,
            signer,
            issuer,
            creator,
            annotation,
            issue_date: now,
            ids: &RandomIds,
            annotation_text: true,
        },
        |_| {},
    )?;
    let report = opts.verify.then(|| {
        kdcp_dcp::verify::verify(
            out,
            &kdcp_dcp::verify::Options {
                check_hashes: false,
                ..Default::default()
            },
        )
    });
    Ok(MergedDcp {
        dir: out.to_path_buf(),
        cpl_id: merged.id,
        frames: total,
        reels: n,
        warnings,
        report,
    })
}
