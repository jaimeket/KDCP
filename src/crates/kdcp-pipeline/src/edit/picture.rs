//! Re-encoding a DCP's picture: each frame is decoded to X'Y'Z', resized there when the
//! resolution changes, and encoded again. There is no trip through RGB, so colours outside P3
//! survive.

use std::collections::BTreeMap;

use anyhow::{Context, bail};
use crossbeam_channel::bounded;
use kdcp_core::FrameRate;
use kdcp_image::{RgbF32Image, Xyz12Image};
use kdcp_j2k::{J2kDecoder, J2kEncoder, J2kParams, OpenJpeg};
use kdcp_mxf::TrackFileWriter;
use kdcp_project::{JpegQuality, Resolution, VisualWeighting};
use serde::{Deserialize, Serialize};

use super::copy::Source;
use crate::cache::{CACHE_VERSION, FrameCache};
use crate::{CancelToken, Cancelled};

/// New JPEG2000 settings for the picture. What is `None` stays: the resolution as it is, the
/// bandwidth at the DCI limit (250 Mbit/s, a ceiling), the quality at Standard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PictureEdit {
    pub bandwidth_mbps: Option<u32>,
    pub quality: Option<JpegQuality>,
    pub resolution: Option<Resolution>,
    pub visual_weighting: VisualWeighting,
}

pub(crate) struct Reencoder<'a> {
    pub params: J2kParams,
    /// The new picture size.
    pub size: (u32, u32),
    pub encoder: Box<dyn J2kEncoder>,
    pub cache: FrameCache,
    pub threads: usize,
    pub cancel: &'a CancelToken,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub encoded: u64,
    pub cached: u64,
}

/// The size of a `from` picture at `resolution`: exactly double or half, as the DCI containers
/// are (1998×1080 ↔ 3996×2160, 2048×858 ↔ 4096×1716, 2048×1080 ↔ 4096×2160).
pub(crate) fn resized(from: (u32, u32), resolution: Option<Resolution>) -> (u32, u32) {
    let four_k = is_4k(from);
    match resolution {
        Some(Resolution::TwoK) if four_k => (from.0 / 2, from.1 / 2),
        Some(Resolution::FourK) if !four_k => (from.0 * 2, from.1 * 2),
        _ => from,
    }
}

pub(crate) fn is_4k(size: (u32, u32)) -> bool {
    size.0 > 2048 || size.1 > 1080
}

/// The encoder settings for a picture that becomes `size` at `fps`.
pub(crate) fn params(
    edit: &PictureEdit,
    size: (u32, u32),
    fps: FrameRate,
) -> anyhow::Result<J2kParams> {
    let mbps = edit.bandwidth_mbps.unwrap_or(kdcp_project::DCI_MAX_MBPS);
    if mbps == 0 || mbps > kdcp_project::DCI_MAX_MBPS {
        bail!(
            "JPEG2000 bandwidth must be 1–{} Mbit/s",
            kdcp_project::DCI_MAX_MBPS
        );
    }
    let quality = match edit.quality.unwrap_or_default() {
        JpegQuality::Standard => kdcp_j2k::Quality::Standard,
        JpegQuality::High => kdcp_j2k::Quality::High,
        JpegQuality::Maximum => kdcp_j2k::Quality::Maximum,
    };
    Ok(if is_4k(size) {
        if fps.fps() > 30 {
            bail!("DCI 4K stops at 30 fps and this DCP runs at {}", fps.fps());
        }
        J2kParams::cinema_4k(mbps, fps)
    } else {
        J2kParams::cinema_2k(mbps, fps)
    }
    .with_quality(quality)
    .with_viewing_distance(edit.visual_weighting.distance()))
}

/// Resizes X'Y'Z' code values with the same Lanczos3 filter `make` uses on its sources.
pub(crate) fn resize_xyz(img: &Xyz12Image, size: (u32, u32)) -> anyhow::Result<Xyz12Image> {
    if (img.width(), img.height()) == size {
        return Ok(img.clone());
    }
    let f: Vec<f32> = img.data().iter().map(|&v| v as f32).collect();
    let f = RgbF32Image::from_vec(img.width(), img.height(), f)?;
    let out = kdcp_image::resize::resize(&f, size.0, size.1)?;
    let codes = out
        .data()
        .iter()
        .map(|v| (v + 0.5).clamp(0.0, 4095.0) as u16)
        .collect();
    Ok(Xyz12Image::from_vec(size.0, size.1, codes)?)
}

impl Reencoder<'_> {
    fn frame(&self, codestream: &[u8]) -> anyhow::Result<(Vec<u8>, bool)> {
        let mut h = blake3::Hasher::new();
        h.update(CACHE_VERSION.as_bytes());
        h.update(b"edit");
        h.update(format!("{:?}{:?}", self.params, self.size).as_bytes());
        h.update(codestream);
        let key = *h.finalize().as_bytes();
        if let Some(done) = self.cache.get(&key) {
            return Ok((done, true));
        }
        let xyz = OpenJpeg.decode(codestream, 0)?;
        let out = self
            .encoder
            .encode(&resize_xyz(&xyz, self.size)?, &self.params)?;
        self.cache.put(&key, &out);
        Ok((out, false))
    }

    /// Re-encodes every frame of `sources` in order into `w` (left then right eye for 3D).
    /// `tick` is called after each picture written.
    pub fn run(
        &self,
        sources: &mut [Source],
        w: &mut TrackFileWriter,
        tick: &mut dyn FnMut(),
    ) -> anyhow::Result<Counts> {
        type Item = (u64, anyhow::Result<Vec<u8>>);
        type Done = (u64, anyhow::Result<(Vec<u8>, bool)>);
        let threads = self.threads.max(1);
        let expected: u64 = sources
            .iter()
            .map(|s| s.len * if s.file.is_stereo() { 2 } else { 1 })
            .sum();
        // Bounds the frames held at once, so one slow frame can't let the others pile up.
        let (permit_tx, permit_rx) = bounded::<()>(threads * 4);
        let (work_tx, work_rx) = bounded::<Item>(threads * 2);
        let (done_tx, done_rx) = bounded::<Done>(threads * 4);
        let memory = kdcp_core::memory::MemoryGuard::start();
        std::thread::scope(|s| {
            s.spawn(move || {
                let mut n = 0;
                for src in sources {
                    let eyes: &[bool] = if src.file.is_stereo() {
                        &[false, true]
                    } else {
                        &[false]
                    };
                    for f in 0..src.len {
                        for &right in eyes {
                            let data = src.read(f, right);
                            let failed = data.is_err();
                            if permit_tx.send(()).is_err()
                                || work_tx.send((n, data)).is_err()
                                || failed
                            {
                                return;
                            }
                            n += 1;
                        }
                    }
                }
            });
            for _ in 0..threads {
                let (work_rx, done_tx) = (work_rx.clone(), done_tx.clone());
                s.spawn(move || {
                    for (n, data) in work_rx {
                        let r = data.and_then(|d| self.frame(&d));
                        if done_tx.send((n, r)).is_err() {
                            return;
                        }
                    }
                });
            }
            drop((work_rx, done_tx));

            // Dropping the receivers when this returns stops the other threads.
            let (done_rx, permit_rx) = (done_rx, permit_rx);
            let mut waiting = BTreeMap::new();
            let (mut next, mut counts) = (0, Counts::default());
            while next < expected {
                if self.cancel.is_cancelled() {
                    return Err(Cancelled.into());
                }
                if let Some(why) = memory.tripped() {
                    anyhow::bail!("{why}");
                }
                let (n, r) = done_rx.recv().context("the encoder stopped early")?;
                waiting.insert(n, r.with_context(|| format!("picture {n}"))?);
                while let Some((data, cached)) = waiting.remove(&next) {
                    w.write_frame(&data)?;
                    let _ = permit_rx.recv();
                    if cached {
                        counts.cached += 1;
                    } else {
                        counts.encoded += 1;
                    }
                    next += 1;
                    tick();
                }
            }
            Ok(counts)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containers_double_and_halve() {
        let r = |s, to| resized(s, Some(to));
        assert_eq!(r((3996, 2160), Resolution::TwoK), (1998, 1080));
        assert_eq!(r((4096, 1716), Resolution::TwoK), (2048, 858));
        assert_eq!(r((2048, 1080), Resolution::FourK), (4096, 2160));
        assert_eq!(r((2048, 858), Resolution::TwoK), (2048, 858));
        assert_eq!(resized((3996, 2160), None), (3996, 2160));
    }

    #[test]
    fn flat_fields_keep_their_code_through_a_resize() {
        let img = Xyz12Image::from_vec(64, 32, vec![1234; 64 * 32 * 3]).unwrap();
        let out = resize_xyz(&img, (32, 16)).unwrap();
        assert!(out.data().iter().all(|v| *v == 1234));
    }
}
