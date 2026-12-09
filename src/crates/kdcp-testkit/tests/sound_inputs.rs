//! Phase 11, S0 (end to end): `make_dcp` on the sync set of the Ketkino corpus, one file per sound
//! format. Each file is 10 s with a different tone per channel and a 10 ms beep at exactly 2.000 s
//! (not on the LFE). The DCP's sound track must have the exact length, the beep where ffmpeg's
//! decode of the same file has it, every tone in the right DCP channel, and at least 70 dB SNR
//! against ffmpeg (50 dB when the source is resampled, since the resamplers differ).
//!
//! `cargo test -p kdcp-testkit --test sound_inputs -- --ignored --nocapture survey` prints every
//! file, including the formats that don't work yet (`Gap` in `FILES`).

use std::path::{Path, PathBuf};

use kdcp_core::Timestamp;
use kdcp_crypto::{ChainSpec, generate_chain};
use kdcp_dcp::cpl::ContentKind;
use kdcp_mxf::{Descriptor, TrackFile};
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::{MakeOptions, make_dcp};
use kdcp_project::{Content, Film};
use kdcp_testkit::{Tool, require};

const RATE: usize = 48_000;
const SECONDS: usize = 10;
/// The beep starts at 2.000 s; the detector fires a few samples later, where the sine first
/// passes the threshold.
const BEEP_AFTER: usize = 2 * RATE - RATE / 10;
const THRESHOLD: f32 = 0.45;

/// The tone in each source channel, in the 5.1 order L R C LFE Ls Rs (the DCP's order too).
const TONES_51: [f64; 6] = [300.0, 400.0, 500.0, 60.0, 700.0, 800.0];

#[derive(Clone, Copy)]
enum Status {
    Works,
    /// Fails today; the Phase 11 task that fixes it and what goes wrong.
    Gap(&'static str),
}
use Status::{Gap, Works};

/// (corpus file, source channels, resampled, status).
const FILES: &[(&str, usize, bool, Status)] = &[
    ("gen/sync_51.wav", 6, false, Works),
    ("gen/sync_51_pcm.mov", 6, false, Works),
    ("gen/sync_stereo.mp3", 2, false, Works),
    ("gen/sync_stereo_44k.mp3", 2, true, Works),
    ("gen/sync_51_aac.m4a", 6, false, Works),
    (
        "gen/sync_51_heaac.m4a",
        6,
        false,
        Gap("S4: HE-AAC decoded as LC"),
    ),
    ("gen/sync_51_alac.m4a", 6, false, Gap("S5: no ALAC decoder")),
    ("gen/sync_51.ac3", 6, false, Gap("S6: no raw AC-3 demuxer")),
    (
        "gen/sync_51.ec3",
        6,
        false,
        Gap("S7: no raw E-AC-3 demuxer or decoder"),
    ),
];

fn corpus_dir() -> PathBuf {
    std::env::var_os("KETKINO_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap())
                .join(".local/kdcp-tools/ketkino-corpus")
        })
}

/// Planar f32 channels of the first audio stream as ffmpeg decodes it, at 48 kHz.
fn ffmpeg_decode(ffmpeg: &Path, file: &Path, channels: usize) -> Vec<Vec<f32>> {
    let out = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(file)
        .args([
            "-map",
            "0:a:0",
            "-ar",
            "48000",
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let samples: Vec<f32> = out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    (0..channels)
        .map(|c| samples.iter().skip(c).step_by(channels).copied().collect())
        .collect()
}

/// Makes a 24 fps DCP from the file alone (black picture) and returns its sound track as planar f32.
fn make_and_read(dir: &Path, file: &Path) -> Result<Vec<Vec<f32>>, String> {
    let mut film = Film::new("Sound Test");
    film.dcp.content_kind = ContentKind::Test;
    film.dcp.frame_rate = Some(kdcp_core::FrameRate::FPS_24);
    film.isdcf.rating = Some("NR".into());
    let mut c = Content::new(file.to_path_buf());
    examine_content(&mut c, film.audio.channels).map_err(|e| format!("examine: {e:#}"))?;
    film.content.push(c);
    let signer = generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))
    .unwrap();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(dir.join("project")),
            signer: Some(&signer),
            ..MakeOptions::default()
        },
    )
    .map_err(|e| format!("make: {e:#}"))?;
    for entry in std::fs::read_dir(&made.dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "mxf") {
            continue;
        }
        let mut track = TrackFile::open(&path).unwrap();
        let &Descriptor::Sound { channels, bits, .. } = track.descriptor() else {
            continue;
        };
        assert_eq!(bits, 24);
        let channels = channels as usize;
        let mut planes = vec![Vec::new(); channels];
        for n in 0..track.duration() {
            let frame = track.read_frame(n, None).unwrap();
            for (i, s) in frame.as_chunks::<3>().0.iter().enumerate() {
                let v = i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8;
                planes[i % channels].push(v as f32 / 8_388_608.0);
            }
        }
        return Ok(planes);
    }
    Err("no sound track in the DCP".into())
}

/// Where the beep starts: the first sample past the threshold after `BEEP_AFTER`.
fn beep(x: &[f32]) -> Option<usize> {
    x.iter()
        .skip(BEEP_AFTER)
        .position(|v| v.abs() > THRESHOLD)
        .map(|i| i + BEEP_AFTER)
}

/// The strength of `freq` in `x` over 0.5–1.5 s (before the beep), by Goertzel.
fn tone(x: &[f32], freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / RATE as f64;
    let (mut s1, mut s2) = (0f64, 0f64);
    for &v in &x[RATE / 2..RATE * 3 / 2] {
        let s0 = v as f64 + 2.0 * w.cos() * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2).sqrt() / RATE as f64
}

fn snr(ours: &[f32], theirs: &[f32]) -> f64 {
    let (mut sig, mut err) = (0f64, 0f64);
    for (a, b) in ours.iter().zip(theirs) {
        sig += (*b as f64).powi(2);
        err += ((a - b) as f64).powi(2);
    }
    if err == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (sig / err).log10()
    }
}

/// One file: `Ok` holds a summary, `Err` what is wrong.
fn check(ffmpeg: &Path, name: &str, channels: usize, resampled: bool) -> Result<String, String> {
    let file = corpus_dir().join(name);
    let dir = tempfile::tempdir().unwrap();
    let ours = make_and_read(dir.path(), &file)?;
    let theirs = ffmpeg_decode(ffmpeg, &file, channels);
    let mut problems = Vec::new();

    // Length: 10 s at 24 fps is 240 frames of 2000 samples.
    if ours[0].len() != SECONDS * RATE {
        problems.push(format!("{} samples, not {}", ours[0].len(), SECONDS * RATE));
    }
    // Channel order: source channel c lands in DCP channel c (5.1 → 5.1, stereo → L/R), and its
    // tone is the strongest there.
    for (c, &f) in TONES_51.iter().enumerate().take(channels) {
        let best = (0..ours.len().min(6))
            .max_by(|&a, &b| tone(&ours[a], f).total_cmp(&tone(&ours[b], f)))
            .unwrap();
        if best != c || tone(&ours[c], f) < 0.01 {
            problems.push(format!(
                "the {f} Hz tone of channel {c} is in DCP channel {best}"
            ));
        }
    }
    // Sync: the beep where ffmpeg has it, in every channel that has one.
    let mut offsets = Vec::new();
    for c in (0..channels).filter(|&c| c != 3) {
        match (beep(&ours[c]), beep(&theirs[c])) {
            (Some(a), Some(b)) => offsets.push(a as i64 - b as i64),
            (a, b) => problems.push(format!("channel {c}: beep at {a:?}, ffmpeg {b:?}")),
        }
    }
    let worst = offsets.iter().map(|o| o.abs()).max().unwrap_or(0);
    if worst > i64::from(resampled) {
        problems.push(format!("beep offsets vs ffmpeg {offsets:?} samples"));
    }
    // Level and noise against ffmpeg, all channels together.
    let n = ours[0].len().min(theirs[0].len());
    let a: Vec<f32> = (0..channels).flat_map(|c| ours[c][..n].to_vec()).collect();
    let b: Vec<f32> = (0..channels)
        .flat_map(|c| theirs[c][..n].to_vec())
        .collect();
    let db = snr(&a, &b);
    let bar = if resampled { 50.0 } else { 70.0 };
    if db < bar {
        problems.push(format!("SNR {db:.1} dB < {bar}"));
    }
    let summary = format!(
        "SNR {db:.1} dB, beep offsets {offsets:?}, {} samples",
        ours[0].len()
    );
    if problems.is_empty() {
        Ok(summary)
    } else {
        Err(format!("{} ({summary})", problems.join("; ")))
    }
}

#[test]
#[ignore = "a report: run with --ignored --nocapture"]
fn survey() {
    let Some(ffmpeg) = require(Tool::Ffmpeg) else {
        return;
    };
    for &(name, channels, resampled, status) in FILES {
        if !corpus_dir().join(name).exists() {
            eprintln!("SKIP  {name} (cargo xtask fetch-corpus in ketkino/)");
            continue;
        }
        let gap = match status {
            Works => String::new(),
            Gap(why) => format!("   [known gap, {why}]"),
        };
        match check(&ffmpeg, name, channels, resampled) {
            Ok(m) => eprintln!("ok    {name}: {m}{gap}"),
            Err(m) => eprintln!("FAIL  {name}: {m}{gap}"),
        }
    }
}

/// Every format marked `Works` makes a DCP whose sound matches.
#[test]
fn working_formats_make_correct_sound_tracks() {
    let Some(ffmpeg) = require(Tool::Ffmpeg) else {
        return;
    };
    let mut failed = Vec::new();
    for &(name, channels, resampled, _) in FILES.iter().filter(|f| matches!(f.3, Works)) {
        if !corpus_dir().join(name).exists() {
            eprintln!(
                "SKIPPED: {name} not in the Ketkino corpus (cargo xtask fetch-corpus in ketkino/)"
            );
            continue;
        }
        match check(&ffmpeg, name, channels, resampled) {
            Ok(m) => eprintln!("ok    {name}: {m}"),
            Err(m) => failed.push(format!("{name}: {m}")),
        }
    }
    assert!(
        failed.is_empty(),
        "{} file(s) failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Every known gap still fails, so a fix can't go unnoticed: mark it `Works` when it lands.
#[test]
fn known_gaps_still_fail() {
    let Some(ffmpeg) = require(Tool::Ffmpeg) else {
        return;
    };
    let mut fixed = Vec::new();
    for &(name, channels, resampled, status) in FILES {
        let Gap(why) = status else { continue };
        if corpus_dir().join(name).exists() && check(&ffmpeg, name, channels, resampled).is_ok() {
            fixed.push(format!("{name} ({why})"));
        }
    }
    assert!(
        fixed.is_empty(),
        "these now pass: mark them Works in FILES:\n{}",
        fixed.join("\n")
    );
}
