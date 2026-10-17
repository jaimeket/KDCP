//! Editing an existing DCP without its source (plan Phase 8): a new composition over the same
//! track files with a changed title, content kind, ratings or markers, re-hashed and re-signed.
//! The track files are hard-linked into the new folder (or copied across volumes), so nothing
//! is re-encoded and an encrypted DCP keeps its keys and KDMs' key ids.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use kdcp_core::{RandomIds, Timestamp, Uuid};
use kdcp_crypto::Signer;
use kdcp_dcp::cpl::{ContentKind, Marker, Rating, ReelMarkers};
use kdcp_dcp::reader::Dcp;
use kdcp_dcp::{PackageOptions, TrackFileEntry, write_package};

use crate::make::prepare_output;

/// What to change; everything left `None` or empty stays as it is.
#[derive(Clone, Debug, Default)]
pub struct EditOptions {
    /// New ContentTitleText (and AnnotationText, which Bv2.1 keeps equal to it).
    pub title: Option<String>,
    pub content_kind: Option<ContentKind>,
    /// Replaces the ratings when given.
    pub ratings: Option<Vec<Rating>>,
    /// Markers to set, as (label, frame offset from the composition start); an existing
    /// marker with the same label is replaced.
    pub markers: Vec<(String, u64)>,
    /// Labels of markers to remove.
    pub remove_markers: Vec<String>,
    /// Copy the track files instead of hard-linking them.
    pub copy: bool,
}

pub struct EditedDcp {
    pub dir: PathBuf,
    pub cpl_id: Uuid,
}

/// Writes a new DCP in `out` from composition `cpl_index` of `src`.
pub fn edit_dcp(
    src: &Path,
    cpl_index: usize,
    out: &Path,
    opts: &EditOptions,
    signer: Option<&Signer>,
) -> anyhow::Result<EditedDcp> {
    let dcp = Dcp::open(src).with_context(|| src.display().to_string())?;
    let source = dcp
        .cpls
        .get(cpl_index)
        .with_context(|| format!("the DCP has no composition #{cpl_index}"))?;
    if out == src {
        bail!("write the edited DCP to a different folder");
    }
    let mut cpl = source.cpl.clone();

    // Metadata.
    if let Some(title) = &opts.title {
        cpl.content_title = title.clone();
        cpl.annotation = Some(title.clone());
        if let Some(m) = &mut cpl.metadata {
            m.full_title = title.clone();
        }
    }
    if let Some(k) = opts.content_kind {
        cpl.content_kind = k;
    }
    if let Some(r) = &opts.ratings {
        cpl.ratings = r.clone();
    }

    // Markers.
    let mut starts = Vec::new();
    let mut at = 0u64;
    for r in &cpl.reels {
        starts.push(at);
        at += r.duration();
    }
    let total = at;
    for (label, offset) in &opts.markers {
        if *offset >= total {
            bail!("marker {label} at frame {offset} is past the end ({total} frames)");
        }
    }
    let touched: Vec<&String> = opts
        .markers
        .iter()
        .map(|m| &m.0)
        .chain(&opts.remove_markers)
        .collect();
    if !touched.is_empty() {
        for reel in &mut cpl.reels {
            if let Some(mk) = &mut reel.markers {
                mk.markers.retain(|m| !touched.contains(&&m.label));
            }
        }
        for (label, offset) in &opts.markers {
            let ri = starts.iter().rposition(|s| s <= offset).unwrap_or(0);
            let reel = &mut cpl.reels[ri];
            let mk = reel.markers.get_or_insert_with(|| ReelMarkers {
                id: Uuid::new_v4(),
                markers: Vec::new(),
            });
            mk.markers.push(Marker {
                label: label.clone(),
                offset: offset - starts[ri],
            });
        }
        for reel in &mut cpl.reels {
            if let Some(mk) = &mut reel.markers {
                mk.markers.sort_by_key(|m| m.offset);
            }
            if reel.markers.as_ref().is_some_and(|m| m.markers.is_empty()) {
                reel.markers = None;
            }
        }
    }

    // New identity.
    let now = Timestamp::now();
    cpl.id = Uuid::new_v4();
    cpl.issue_date = now;
    if let Some(m) = &mut cpl.metadata {
        m.id = Uuid::new_v4();
    }

    let files = composition_files(&dcp, &cpl, src);
    prepare_output(out, false)?;
    link_files(src, out, &files, opts.copy)?;
    let tracks: Vec<TrackFileEntry> = files
        .iter()
        .map(|(id, rel)| TrackFileEntry {
            id: *id,
            file_name: rel.to_string_lossy().replace('\\', "/"),
        })
        .collect();
    let pkl_source = dcp.pkls.first().map(|p| &p.pkl);
    let (issuer, creator) = (cpl.issuer.clone(), cpl.creator.clone());
    let annotation = pkl_source
        .and_then(|p| p.annotation.clone())
        .filter(|_| opts.title.is_none())
        .unwrap_or_else(|| cpl.content_title.clone());
    write_package(
        out,
        &mut cpl,
        &tracks,
        &PackageOptions {
            standard: dcp.standard,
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
    Ok(EditedDcp {
        dir: out.to_path_buf(),
        cpl_id: cpl.id,
    })
}

/// The files of `cpl` that live in the DCP folder `src`, as (asset id, path relative to
/// `src`): its assets, and (for Interop subtitles) the fonts next to the subtitle XML. Assets of
/// another DCP (a version file's OV) stay where they are.
pub(crate) fn composition_files(
    dcp: &Dcp,
    cpl: &kdcp_dcp::cpl::Cpl,
    src: &Path,
) -> Vec<(Uuid, PathBuf)> {
    let mut ids: Vec<Uuid> = Vec::new();
    for r in &cpl.reels {
        ids.extend(r.picture.iter().map(|p| p.asset.id));
        ids.extend(r.sound.iter().map(|a| a.id));
        ids.extend(r.subtitle.iter().map(|a| a.id));
    }
    let mut files: Vec<(Uuid, PathBuf)> = Vec::new();
    for id in &ids {
        let Some(path) = dcp.assets.get(id) else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(src) else {
            continue;
        };
        if !files.iter().any(|f| f.0 == *id) {
            files.push((*id, rel.to_path_buf()));
        }
    }
    if dcp.standard == kdcp_dcp::Standard::Interop {
        for pkl in &dcp.pkls {
            for a in &pkl.pkl.assets {
                let Some(path) = dcp.assets.get(&a.id) else {
                    continue;
                };
                let Ok(rel) = path.strip_prefix(src) else {
                    continue;
                };
                let in_subtitle_folder = rel.parent().is_some_and(|p| !p.as_os_str().is_empty())
                    && files
                        .iter()
                        .any(|f| f.1.parent() == rel.parent() && f.0 != a.id);
                if in_subtitle_folder && !files.iter().any(|f| f.0 == a.id) {
                    files.push((a.id, rel.to_path_buf()));
                }
            }
        }
    }
    files
}

/// Hard-links (or copies, across volumes or with `copy`) each file from `src` into `out`.
pub(crate) fn link_files(
    src: &Path,
    out: &Path,
    files: &[(Uuid, PathBuf)],
    copy: bool,
) -> anyhow::Result<()> {
    for (_, rel) in files {
        let (from, to) = (src.join(rel), out.join(rel));
        if to.exists() {
            continue; // the same track file reached from two compositions
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if copy || std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to).with_context(|| from.display().to_string())?;
        }
    }
    Ok(())
}
