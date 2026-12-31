//! Immersive audio (IAB, SMPTE ST 2098-2) made elsewhere, carried in a DCP next to the sound
//! (ST 429-18, ST 429-19). The bitstream's frames are copied as they are, one track file per
//! reel; the sound pass adds the sync signal to channel 14 (`audio::write_sound`).

use std::ops::Range;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use kdcp_core::{FrameRate, Uuid};
use kdcp_mxf::iab::FrameHeader;
use kdcp_mxf::{ContentKey, Descriptor, TrackFile, sync};
use kdcp_project::{Film, ImmersiveAudio};

use crate::CancelToken;
use crate::edit::copy::{Output, Source};

/// Key type of immersive audio in KDMs (ST 430-1).
pub(crate) const KEY_TYPE: &str = "MDEK";

/// The film's immersive audio on the DCP's timeline, checked.
pub(crate) struct Immersive {
    /// Files in playing order: path, the edit unit where each starts, and how many it plays.
    files: Vec<(PathBuf, u64, u64)>,
    pub warnings: Vec<String>,
}

/// Checks the film's immersive audio and what the DCP needs to carry it, so a make stops here and
/// not halfway. `None` if the film has none.
pub(crate) fn check(film: &Film, fps: FrameRate, frames: u64) -> anyhow::Result<Option<Immersive>> {
    let Some(immersive) = &film.immersive_audio else {
        return Ok(None);
    };
    let need = |ok: bool, what: &str| {
        if !ok {
            bail!("immersive audio needs {what}");
        }
        Ok(())
    };
    need(
        !immersive.files.is_empty(),
        "at least one file (immersive_audio=<MXF>)",
    )?;
    need(
        film.dcp.standard == kdcp_dcp::Standard::Smpte && film.dcp.compat.wild_audio,
        "a SMPTE DCP with MCA labels (dcp.standard=Smpte, dcp.compat.wild_audio=true)",
    )?;
    need(
        film.audio.channels == ImmersiveAudio::CHANNELS,
        "16 sound channels (audio.channels=16); its sync signal uses channel 14",
    )?;
    need(
        sync::SyncSignal::new(Uuid::nil(), fps, film.audio.sample_rate).is_some(),
        "24, 25, 30, 48, 50 or 60 fps and 48 or 96 kHz sound",
    )?;
    crate::audio::check_channel_is_free(film, sync::CHANNEL, "the immersive audio's sync signal")?;

    let mut files = Vec::new();
    for path in &immersive.files {
        let name = path.display();
        let mut tf = TrackFile::open(path).with_context(|| {
            format!("{name}: not an immersive audio track file (an MXF made for DCPs, ST 429-18)")
        })?;
        let first = match *tf.descriptor() {
            Descriptor::Immersive { first_frame, .. } => first_frame as u64,
            Descriptor::AuxData { .. } => {
                bail!("{name}: it holds another kind of auxiliary data, not immersive audio (IAB)")
            }
            _ => bail!("{name}: it holds picture, sound or subtitles, not immersive audio"),
        };
        if tf.key_id().is_some() {
            bail!(
                "{name}: it is encrypted. Ask for an unencrypted file; the DCP's own encryption \
                 protects it"
            );
        }
        if tf.edit_rate() != (fps.fps(), 1) {
            let (n, d) = tf.edit_rate();
            bail!(
                "{name}: it runs at {} fps and the DCP at {}",
                n as f64 / d.max(1) as f64,
                fps.fps()
            );
        }
        if first >= tf.duration() {
            bail!("{name}: it has nothing after its first frame of action ({first})");
        }
        let len = tf.duration() - first;
        for f in [first, first + len / 2, first + len - 1] {
            check_frame(&tf.read_frame(f, None)?, fps, f).with_context(|| name.to_string())?;
        }
        files.push((path.clone(), first, len));
    }
    let total: u64 = files.iter().map(|f| f.2).sum();
    if total < frames {
        bail!(
            "the immersive audio lasts {total} frames and the DCP {frames}: it must cover the \
             whole DCP"
        );
    }
    let mut warnings = Vec::new();
    if total > frames {
        warnings.push(format!(
            "the immersive audio lasts {total} frames and the DCP {frames}; its end is cut off"
        ));
    }
    Ok(Some(Immersive { files, warnings }))
}

/// Fails if frame `n` can't be in a DCP at `fps`.
pub(crate) fn check_frame(data: &[u8], fps: FrameRate, n: u64) -> anyhow::Result<()> {
    let Some(h) = FrameHeader::parse(data) else {
        bail!("frame {n} is not an immersive audio (IAB) frame");
    };
    if let Some(p) = h.problem(fps, data.len()) {
        bail!("frame {n}: {p}");
    }
    Ok(())
}

impl Immersive {
    /// Writes one track file per reel; returns their ids and names.
    pub fn write(
        &self,
        reels: &[Range<u64>],
        dir: &Path,
        fps: FrameRate,
        key: Option<ContentKey>,
        cancel: &CancelToken,
    ) -> anyhow::Result<Vec<(Uuid, String)>> {
        let out = Output {
            dir,
            key,
            fps,
            interop: false,
            cancel,
        };
        let mut written = Vec::new();
        for reel in reels {
            let mut sources = Vec::new();
            let mut start = 0;
            for (path, first, len) in &self.files {
                let from = reel.start.max(start);
                let to = reel.end.min(start + len);
                if from < to {
                    let name = path.display().to_string();
                    sources.push(Source {
                        file: TrackFile::open(path).with_context(|| name.clone())?,
                        key: None,
                        at: first + from - start,
                        len: to - from,
                        name,
                    });
                }
                start += len;
            }
            written.extend(out.immersive(&mut sources)?.files);
        }
        Ok(written)
    }
}
