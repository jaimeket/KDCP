//! Examining content: what kind it is, its size, frame rate, length and audio streams.

use std::path::Path;

use crate::j2k_source::{J2K_COLOUR, J2kSource};
use anyhow::Context;
use kdcp_core::Rational;
use kdcp_core::memory::MemoryGuard;
use kdcp_media::{IMAGE_EXTENSIONS, MediaBackend, MediaInfo, StreamSelection};
use kdcp_project::{Content, ContentType, Examined, ExaminedAudio, ExaminedVideo};

/// Probes a file, image-sequence folder or still image.
pub fn examine(path: &Path) -> anyhow::Result<Examined> {
    examine_guarded(path, &MemoryGuard::start())
}

fn examine_guarded(path: &Path, memory: &MemoryGuard) -> anyhow::Result<Examined> {
    let result = examine_steps(path, memory);
    match memory.tripped() {
        Some(why) if result.is_err() => anyhow::bail!("{}: {why}", path.display()),
        _ => result,
    }
}

fn examine_steps(path: &Path, memory: &MemoryGuard) -> anyhow::Result<Examined> {
    if let Some(src) = J2kSource::open(path)? {
        let rate = src.rate.unwrap_or(Rational::integer(24));
        let frames = src.frames();
        return Ok(Examined {
            kind: if path.is_dir() {
                ContentType::ImageSequence
            } else {
                ContentType::Movie
            },
            format: "jpeg2000".into(),
            duration_seconds: Some(frames as f64 / rate.to_f64()),
            video: Some(ExaminedVideo {
                width: src.width,
                height: src.height,
                frame_rate: rate,
                sample_aspect: Rational::integer(1),
                frames,
                colour_space: "xyz".into(),
                full_range: true,
            }),
            audio: Vec::new(),
            j2k: true,
        });
    }
    if path.is_dir() {
        let seq = kdcp_media::ImageSequenceBackend::default()
            .open(path, StreamSelection::default())
            .with_context(|| format!("{}", path.display()))?;
        return Ok(from_info(seq.info(), ContentType::ImageSequence));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "xml") {
        let subs =
            kdcp_subs::Subtitles::load(path).with_context(|| format!("{}", path.display()))?;
        return Ok(Examined {
            kind: ContentType::Subtitles,
            format: ext,
            duration_seconds: Some(subs.entries.iter().map(|e| e.end).fold(0.0, f64::max)),
            video: None,
            audio: Vec::new(),
            j2k: false,
        });
    }
    let is_image = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
    if is_image {
        let img = kdcp_media::load_image(path).with_context(|| format!("{}", path.display()))?;
        return Ok(Examined {
            kind: ContentType::Still,
            format: "image".into(),
            duration_seconds: None,
            video: Some(ExaminedVideo {
                width: img.width(),
                height: img.height(),
                frame_rate: Rational::integer(24),
                sample_aspect: Rational::integer(1),
                frames: 1,
                colour_space: "rgb".into(),
                full_range: true,
            }),
            audio: Vec::new(),
            j2k: false,
        });
    }
    let src = kdcp_media::open_movie(
        path,
        StreamSelection {
            video: true,
            audio: None,
        },
    )
    .with_context(|| format!("{}", path.display()))?;
    let mut ex = from_info(src.info(), ContentType::Movie);
    drop(src);
    // Decode the first frame of every audio stream, so a codec or profile we can't decode is
    // found now, not as a failed (or silent) sound track at the end of a long make.
    for (n, a) in ex.audio.iter_mut().enumerate() {
        if memory.tripped().is_some() {
            anyhow::bail!("out of memory"); // `examine_guarded` says why
        }
        let sel = StreamSelection {
            video: false,
            audio: Some(n),
        };
        match kdcp_media::open_movie(path, sel) {
            // The first frame is decoded by now: its rate and channels are the truth (an
            // implicit HE-AAC stream signals half its rate until then).
            Ok(src) => {
                if let Some(d) = src.info().audio.get(n)
                    && (d.sample_rate, d.channels) != (a.sample_rate, a.channels)
                {
                    a.sample_rate = d.sample_rate;
                    a.codec = d.label.clone();
                    if d.channels != a.channels {
                        a.channels = d.channels;
                        a.channel_mask = d.channel_mask;
                        a.layout = d
                            .channel_mask
                            .and_then(kdcp_audio::layout_name)
                            .map_or_else(|| d.layout.clone(), str::to_string);
                    }
                }
            }
            Err(e) => {
                a.problem = Some(match e {
                    kdcp_media::Error::Open { message, .. } => message,
                    e => e.to_string(),
                });
            }
        }
    }
    // A sound file whose sound can't be decoded is no use at all.
    if ex.video.is_none()
        && !ex.audio.is_empty()
        && let Some(p) = ex.audio.iter().find_map(|a| a.problem.as_ref())
        && ex.audio.iter().all(|a| a.problem.is_some())
    {
        anyhow::bail!("{}: can't decode its sound: {p}", path.display());
    }
    Ok(ex)
}

/// Examines `content.path` and stores the result (and the defaults that follow, like the
/// audio mapping for `dcp_channels`).
pub fn examine_content(content: &mut Content, dcp_channels: u16) -> anyhow::Result<()> {
    let ex = examine(&content.path)?;
    if ex.j2k {
        // X'Y'Z' picture is shown in P3 for the preview and re-encoded from it.
        content.video.colour = J2K_COLOUR;
    }
    content.set_examined(ex, dcp_channels);
    Ok(())
}

/// The number of frames the decoder will actually return. The container's count includes
/// packets an edit list hides (e.g. pre-roll before a stream-copied cut: 733 packets, 721
/// frames shown), so when it disagrees with duration × rate by more than a frame, trust the
/// smaller.
fn frame_count(container: Option<u64>, duration: Option<f64>, fps: f64) -> u64 {
    let from_duration = duration.map(|d| (d * fps).round() as u64);
    match (container, from_duration) {
        (Some(n), Some(d)) if n.abs_diff(d) > 1 => n.min(d),
        (Some(n), _) => n,
        (None, Some(d)) => d,
        (None, None) => 0,
    }
}

fn from_info(info: &MediaInfo, kind: ContentType) -> Examined {
    let video = info.video.as_ref().map(|v| ExaminedVideo {
        width: v.width,
        height: v.height,
        frame_rate: v.frame_rate,
        sample_aspect: v.sample_aspect,
        frames: frame_count(v.frames, info.duration_seconds, v.frame_rate.to_f64()),
        colour_space: v.colour_space.clone(),
        full_range: v.full_range,
    });
    Examined {
        kind,
        format: info.format.clone(),
        duration_seconds: info.duration_seconds,
        video,
        audio: info
            .audio
            .iter()
            .map(|a| ExaminedAudio {
                codec: a.label.clone(),
                channels: a.channels,
                sample_rate: a.sample_rate,
                layout: a
                    .channel_mask
                    .and_then(kdcp_audio::layout_name)
                    .map_or_else(|| a.layout.clone(), str::to_string),
                lufs: None,
                peak_dbfs: None,
                problem: None,
                channel_mask: a.channel_mask,
                time_reference_seconds: a.time_reference_seconds,
                dialnorm_db: a.ac3.map(|i| i.dialnorm_db),
                matrix_surround: a.ac3.is_some_and(|i| i.matrix_surround),
                dual_mono: a.ac3.is_some_and(|i| i.dual_mono),
                objects_dropped: a.ac3.is_some_and(|i| i.objects),
            })
            .collect(),
        j2k: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runaway swap stops the examination with the reason; without it the same file is fine.
    #[test]
    fn stops_when_memory_runs_out() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        // 0.1 s of silence: 48 kHz, mono, 16 bits.
        let data = vec![0u8; 9600];
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend(48000u32.to_le_bytes());
        wav.extend(96000u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(data);
        std::fs::write(&path, wav).unwrap();

        let calm = MemoryGuard::simulated(|| 0);
        assert_eq!(examine_guarded(&path, &calm).unwrap().audio.len(), 1);

        let reads = AtomicU64::new(0);
        let runaway =
            MemoryGuard::simulated(move || reads.fetch_add(1, Ordering::Relaxed) * (9 << 30));
        while runaway.tripped().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let e = examine_guarded(&path, &runaway).unwrap_err().to_string();
        assert!(e.contains("running out of memory"), "{e}");
    }

    #[test]
    fn edit_list_pre_roll_is_not_counted() {
        assert_eq!(frame_count(Some(733), Some(30.041_667), 24.0), 721);
        assert_eq!(frame_count(Some(250), Some(10.0), 25.0), 250);
        assert_eq!(
            frame_count(Some(251), Some(10.0), 25.0),
            251,
            "rounding slack"
        );
        assert_eq!(frame_count(None, Some(2.0), 25.0), 50);
    }
}
