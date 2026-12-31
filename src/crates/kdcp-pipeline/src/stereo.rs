//! 3D (ST 429-10): the left and right eye are made as two ordinary picture passes over "eye
//! films", then each reel's two track files are interleaved into one stereoscopic file.
//! This reuses the whole 2D picture pipeline and its frame cache.

use std::path::Path;

use anyhow::{Context, bail};
use kdcp_core::Uuid;
use kdcp_mxf::{ContentKey, Essence, PictureInfo, TrackFile, TrackFileWriter, WriterOptions};
use kdcp_project::{Eye, Film};

use crate::video::{PictureReel, VideoJob, VideoResult, write_picture};
use crate::{Cancelled, Progress};

/// The film as one eye sees it: content for the other eye is dropped, and side-by-side or
/// top-bottom frames are cropped to this eye's half and un-squeezed.
pub(crate) fn eye_film(film: &Film, right: bool) -> Film {
    let mut f = film.clone();
    f.dcp.three_d = false;
    f.content = film
        .content
        .iter()
        .filter(|c| match c.video.eye {
            Eye::Left => !right,
            Eye::Right => right,
            _ => true,
        })
        .cloned()
        .map(|mut c| {
            let Some(v) = c.examined.as_ref().and_then(|e| e.video.as_ref()) else {
                return c;
            };
            let (w, h, sar) = (v.width, v.height, v.sample_aspect.to_f64());
            let crop = c.video.crop;
            match c.video.eye {
                Eye::SideBySide => {
                    let half = w / 2;
                    if right {
                        c.video.crop.left = crop.left.max(half);
                    } else {
                        c.video.crop.right = crop.right.max(w - half);
                    }
                    c.video.sample_aspect_override =
                        Some(c.video.sample_aspect_override.unwrap_or(sar) * 2.0);
                }
                Eye::TopBottom => {
                    let half = h / 2;
                    if right {
                        c.video.crop.top = crop.top.max(half);
                    } else {
                        c.video.crop.bottom = crop.bottom.max(h - half);
                    }
                    c.video.sample_aspect_override =
                        Some(c.video.sample_aspect_override.unwrap_or(sar) * 0.5);
                }
                _ => {}
            }
            c
        })
        .collect();
    f
}

pub(crate) struct EyeJob<'a> {
    /// Left-eye film and its playlist; the right-eye ones.
    pub left: (&'a Film, &'a kdcp_project::playlist::Playlist),
    pub right: (&'a Film, &'a kdcp_project::playlist::Playlist),
    /// Everything else of a normal picture job (`film`/`playlist`/`key` are replaced).
    pub base: VideoJob<'a>,
    pub key: Option<ContentKey>,
}

pub(crate) fn write_picture_3d(job: &EyeJob) -> anyhow::Result<VideoResult> {
    let dir = job.base.dir;
    let progress = job.base.progress;
    let first = |p: Progress| {
        progress(Progress {
            total: p.total * 2,
            ..p
        })
    };
    let second = |p: Progress| {
        progress(Progress {
            done: p.total + p.done,
            total: p.total * 2,
            ..p
        })
    };
    let pass = |film, playlist, progress: &(dyn Fn(Progress) + Sync)| {
        write_picture(&VideoJob {
            film,
            playlist,
            key: None,
            progress,
            ..clone_job(&job.base)
        })
    };
    let l = pass(job.left.0, job.left.1, &first)?;
    let r = pass(job.right.0, job.right.1, &second)?;

    let mut reels = Vec::new();
    for (lr, rr) in l.reels.iter().zip(&r.reels) {
        if lr.frames != rr.frames {
            bail!("the left and right eyes have different lengths");
        }
        let id = Uuid::new_v4();
        let file_name = format!("j2c_{id}.mxf");
        let merged = merge(
            dir,
            &lr.file_name,
            &rr.file_name,
            &file_name,
            id,
            job.base.playlist.frame_rate,
            job.key.clone(),
            &job.base,
        );
        // Remove the per-eye files whether or not the merge worked.
        let _ = std::fs::remove_file(dir.join(&lr.file_name));
        let _ = std::fs::remove_file(dir.join(&rr.file_name));
        merged?;
        reels.push(PictureReel {
            id,
            file_name,
            frames: lr.frames,
        });
    }
    if l.reels.len() != r.reels.len() {
        bail!("the left and right eyes have different reels");
    }
    Ok(VideoResult {
        reels,
        encoded: l.encoded + r.encoded,
        cached: l.cached + r.cached,
        copied: l.copied + r.copied,
        bytes: l.bytes + r.bytes,
        peak_frame_bytes: l.peak_frame_bytes.max(r.peak_frame_bytes),
    })
}

fn clone_job<'a>(j: &VideoJob<'a>) -> VideoJob<'a> {
    VideoJob {
        film: j.film,
        playlist: j.playlist,
        reels: j.reels,
        dir: j.dir,
        cache: j.cache,
        encoder: j.encoder,
        encoder_name: j.encoder_name,
        params: j.params,
        key: j.key.clone(),
        threads: j.threads,
        front_end: j.front_end,
        cancel: j.cancel,
        progress: j.progress,
        burn: j.burn,
        reencode: j.reencode,
        imf: j.imf,
    }
}

#[allow(clippy::too_many_arguments)]
fn merge(
    dir: &Path,
    left: &str,
    right: &str,
    out: &str,
    id: Uuid,
    fps: kdcp_core::FrameRate,
    key: Option<ContentKey>,
    job: &VideoJob,
) -> anyhow::Result<()> {
    let mut l = TrackFile::open(&dir.join(left)).with_context(|| left.to_string())?;
    let mut r = TrackFile::open(&dir.join(right)).with_context(|| right.to_string())?;
    let mut w = TrackFileWriter::create(
        &dir.join(out),
        Essence::Picture(PictureInfo { edit_rate: fps }),
        WriterOptions {
            asset_id: id,
            key,
            interop: job.film.dcp.standard == kdcp_dcp::Standard::Interop,
            stereo: true,
            ..WriterOptions::default()
        },
    )?;
    for n in 0..l.duration() {
        if job.cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        w.write_frame(&l.read_frame(n, None)?)?;
        w.write_frame(&r.read_frame(n, None)?)?;
    }
    w.finish()?;
    Ok(())
}
