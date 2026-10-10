//! A/B: the Ketkino backend against the FFmpeg backend over the Ketkino corpus (ketkino.md §7.2).
//! Probed info must agree; decoded frames and audio must be close and carry the same times.
//! `cargo xtask fetch-corpus` (in ../ketkino) downloads and makes the files; without them the
//! test skips.

use std::path::{Path, PathBuf};

use kdcp_media::{
    AudioBlock, FfmpegBackend, KetkinoBackend, MediaBackend, MediaSource, StreamSelection,
};

fn corpus() -> PathBuf {
    std::env::var_os("KETKINO_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/kdcp-tools/ketkino-corpus")
        })
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn psnr16(a: &[u16], b: &[u16]) -> f64 {
    let sse: f64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| (*x as f64 - *y as f64).powi(2))
        .sum();
    if sse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (65535.0f64.powi(2) / (sse / a.len() as f64)).log10()
    }
}

fn drain_audio(src: &mut dyn MediaSource) -> (Vec<f32>, f64, u16, u32) {
    let (mut samples, mut first, mut ch, mut rate) = (Vec::new(), None, 0, 0);
    while let Some(AudioBlock {
        samples: s,
        time_seconds,
        channels,
        sample_rate,
    }) = src.next_audio().unwrap()
    {
        first.get_or_insert(time_seconds);
        (ch, rate) = (channels, sample_rate);
        samples.extend(s);
    }
    (samples, first.unwrap_or(0.0), ch, rate)
}

#[test]
fn ketkino_agrees_with_ffmpeg_on_the_corpus() {
    let dir = corpus();
    let mut all = Vec::new();
    files(&dir, &mut all);
    all.sort();
    // Whole files that FFmpeg reads as media (not zips' side files, raw conformance streams or damaged ones).
    let usable = |p: &PathBuf| {
        let n = p.strip_prefix(&dir).unwrap().to_string_lossy().into_owned();
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        !n.starts_with("nasty/")
            && !n.starts_with("images/")
            && !n.starts_with("fuzz/")
            && !n.contains("jvt/")
            && !n.starts_with("gen/h264_2160p")
            && !n.starts_with("gen/hevc_2160p10")
            && [
                "mp4", "mov", "mkv", "webm", "ts", "mxf", "wav", "aiff", "flac", "mp3", "ogg",
                "opus", "oga", "m4a",
            ]
            .contains(&ext.as_str())
    };
    let files: Vec<_> = all.into_iter().filter(usable).collect();
    if files.is_empty() {
        eprintln!("SKIPPED: no corpus at {}", dir.display());
        return;
    }
    let (mut compared, mut problems) = (0, Vec::new());
    for path in &files {
        let name = path.strip_prefix(&dir).unwrap().display().to_string();
        let both = StreamSelection::default();
        let mut ff = match FfmpegBackend.open(path, both) {
            Ok(s) => s,
            Err(_) => continue, // FFmpeg can't read it either
        };
        let mut kk = match KetkinoBackend.open(path, both) {
            Ok(s) => s,
            Err(e) => {
                problems.push(format!("{name}: Ketkino can't open it: {e}"));
                continue;
            }
        };
        compared += 1;
        let (fi, ki) = (ff.info().clone(), kk.info().clone());
        if let (Some(a), Some(b)) = (&fi.video, &ki.video) {
            if (a.width, a.height) != (b.width, b.height) {
                problems.push(format!(
                    "{name}: size {}x{} vs {}x{}",
                    b.width, b.height, a.width, a.height
                ));
            }
            if (a.frame_rate.to_f64() - b.frame_rate.to_f64()).abs() > 0.01 * a.frame_rate.to_f64()
            {
                problems.push(format!(
                    "{name}: frame rate {:?} vs {:?}",
                    b.frame_rate, a.frame_rate
                ));
            }
            if a.sample_aspect != b.sample_aspect {
                problems.push(format!(
                    "{name}: SAR {:?} vs {:?}",
                    b.sample_aspect, a.sample_aspect
                ));
            }
            if a.full_range != b.full_range {
                problems.push(format!(
                    "{name}: range full={} vs {}",
                    b.full_range, a.full_range
                ));
            }
            // FFmpeg names its wrappers (libdav1d, mp3float); the codec is the same.
            let base = |c: &str| {
                c.trim_start_matches("lib")
                    .trim_end_matches("float")
                    .replace("dav1d", "av1")
            };
            if base(&a.codec) != base(&b.codec) {
                problems.push(format!("{name}: codec {} vs {}", b.codec, a.codec));
            }
        } else if fi.video.is_some() != ki.video.is_some() {
            problems.push(format!("{name}: video stream present in one only"));
        }
        if fi.audio.len() != ki.audio.len() {
            problems.push(format!(
                "{name}: {} audio streams vs {}",
                ki.audio.len(),
                fi.audio.len()
            ));
        }
        for (a, b) in fi.audio.iter().zip(&ki.audio) {
            let base = |c: &str| {
                c.trim_start_matches("lib")
                    .trim_end_matches("float")
                    .to_string()
            };
            if (a.channels, a.sample_rate, base(&a.codec))
                != (b.channels, b.sample_rate, base(&b.codec))
            {
                problems.push(format!("{name}: audio {:?} vs {:?}", b, a));
            }
        }
        if let (Some(a), Some(b)) = (fi.duration_seconds, ki.duration_seconds)
            && (a - b).abs() > 0.05
        {
            problems.push(format!("{name}: duration {b:.3} vs {a:.3}"));
        }

        // Video: the first frames, then a seek.
        if let (Some(fv), Some(_)) = (&fi.video, &ki.video) {
            let fps = fv.frame_rate.to_f64();
            for n in 0..3 {
                let (Some(a), Some(b)) = (ff.next_video().unwrap(), kk.next_video().unwrap())
                else {
                    break;
                };
                if (a.time_seconds - b.time_seconds).abs() > 0.5 / fps {
                    problems.push(format!(
                        "{name}: frame {n} at {:.4} vs {:.4}",
                        b.time_seconds, a.time_seconds
                    ));
                }
                let db = psnr16(a.image.data(), b.image.data());
                if db < 36.0 {
                    problems.push(format!("{name}: frame {n} PSNR {db:.1} dB"));
                }
            }
            if let Some(d) = fi.duration_seconds.filter(|d| *d > 1.0) {
                let t = (d * 0.4 * fps).round() / fps;
                ff.seek(t).unwrap();
                kk.seek(t).unwrap();
                let (Some(a), Some(b)) = (ff.next_video().unwrap(), kk.next_video().unwrap())
                else {
                    continue;
                };
                // Ketkino lands on the requested frame. FFmpeg sometimes lands later (transport
                // streams, open GOPs); when it lands on the same frame, the pictures must agree.
                // A seek before the first frame (TS files start at an offset) lands on the first frame.
                let half = 0.5 / fps;
                if b.time_seconds < t - half
                    || (b.time_seconds > t + half && a.time_seconds <= t + half)
                {
                    problems.push(format!("{name}: after seeking to {t:.3}, Ketkino's frame is at {:.4} (FFmpeg's at {:.4})", b.time_seconds, a.time_seconds));
                }
                if (a.time_seconds - b.time_seconds).abs() <= 0.5 / fps {
                    let db = psnr16(a.image.data(), b.image.data());
                    if db < 36.0 {
                        problems.push(format!("{name}: frame after seek PSNR {db:.1} dB"));
                    }
                } else {
                    eprintln!(
                        "{name}: FFmpeg landed at {:.4} after seeking to {t:.3} (Ketkino: {:.4})",
                        a.time_seconds, b.time_seconds
                    );
                }
            }
        }
    }
    // Audio over the whole stream, fresh sources.
    for path in &files {
        let name = path.strip_prefix(&dir).unwrap().display().to_string();
        let audio_only = StreamSelection {
            video: false,
            audio: Some(0),
        };
        let (Ok(mut ff), Ok(mut kk)) = (
            FfmpegBackend.open(path, audio_only),
            KetkinoBackend.open(path, audio_only),
        ) else {
            continue;
        };
        if ff.info().audio.is_empty() {
            continue;
        }
        let (a, a_start, ach, ar) = drain_audio(ff.as_mut());
        let (b, b_start, bch, br) = drain_audio(kk.as_mut());
        if (ach, ar) != (bch, br) {
            problems.push(format!(
                "{name}: audio blocks {bch} ch {br} Hz vs {ach} ch {ar} Hz"
            ));
            continue;
        }
        let frame_diff = (a.len() as i64 - b.len() as i64).abs() / ach.max(1) as i64;
        if frame_diff > 2048 {
            problems.push(format!(
                "{name}: {} audio frames vs {}",
                b.len() / bch as usize,
                a.len() / ach as usize
            ));
        }
        if (a_start - b_start).abs() > 0.03 {
            problems.push(format!(
                "{name}: audio starts at {b_start:.3} vs {a_start:.3}"
            ));
        }
        // The middle: ignore 4096 frames at both ends (decoder start-up and last-frame handling).
        let edge = 4096 * ach as usize;
        let n = a.len().min(b.len());
        if n > 4 * edge {
            let (x, y) = (&b[edge..n - edge], &a[edge..n - edge]);
            let (mut sig, mut err) = (0f64, 0f64);
            for (p, q) in x.iter().zip(y) {
                sig += (*q as f64).powi(2);
                err += (*p as f64 - *q as f64).powi(2);
            }
            let snr = if err == 0.0 {
                f64::INFINITY
            } else {
                10.0 * (sig / err).log10()
            };
            if snr < 55.0 && sig > 1e-6 {
                problems.push(format!("{name}: audio SNR {snr:.1} dB"));
            }
        }
    }
    eprintln!(
        "A/B: {compared} files compared, {} problems",
        problems.len()
    );
    assert!(
        problems.is_empty(),
        "{} differences:\n{}",
        problems.len(),
        problems.join("\n")
    );
}
