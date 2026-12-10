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

/// Files whose container says they are longer than the 10 s they were made from, with the DCP
/// length that follows (whole 24 fps frames) and why.
const LONGER: &[(&str, usize, &str)] = &[(
    "gen/sync_51_heaac.m4a",
    242 * 2000,
    "ffmpeg's aac_at muxing writes an edit list 5312 samples past the source's end (ffmpeg decodes 485312 too)",
)];
/// The beep starts at 2.000 s; the detector fires a few samples later, where the sine first
/// passes the threshold.
const BEEP_AFTER: usize = 2 * RATE - RATE / 10;
const THRESHOLD: f32 = 0.45;

/// (tone in Hz, source channel, DCP channel it must land in). The LFE (60 Hz) has no beep.
type Routes = &'static [(f64, usize, usize)];
const R51: Routes = &[
    (300.0, 0, 0),
    (400.0, 1, 1),
    (500.0, 2, 2),
    (60.0, 3, 3),
    (700.0, 4, 4),
    (800.0, 5, 5),
];
const R20: Routes = &[(300.0, 0, 0), (400.0, 1, 1)];
/// Quad (FL FR BL BR) and 5.0 (FL FR FC BL BR): the back pair are the DCP surrounds. Mapped by
/// count instead of by speaker, they'd land on C and LFE.
const RQUAD: Routes = &[(300.0, 0, 0), (400.0, 1, 1), (700.0, 2, 4), (800.0, 3, 5)];
const R50: Routes = &[
    (300.0, 0, 0),
    (400.0, 1, 1),
    (500.0, 2, 2),
    (700.0, 3, 4),
    (800.0, 4, 5),
];

#[derive(Clone, Copy)]
enum Status {
    Works,
    /// Fails today; the Phase 11 task that fixes it and what goes wrong. (None left after S7.)
    #[allow(dead_code)]
    Gap(&'static str),
}
use Status::{Gap, Works};

/// (corpus file, routes, resampled, status).
const FILES: &[(&str, Routes, bool, Status)] = &[
    ("gen/sync_51.wav", R51, false, Works),
    ("gen/sync_51_pcm.mov", R51, false, Works),
    ("gen/sync_quad.wav", RQUAD, false, Works),
    ("gen/sync_50.wav", R50, false, Works),
    ("gen/sync_stereo.mp3", R20, false, Works),
    ("gen/sync_stereo_44k.mp3", R20, true, Works),
    ("gen/sync_stereo_22k.mp3", R20, true, Works),
    ("gen/sync_51_aac.m4a", R51, false, Works),
    ("gen/aac_afconvert.m4a", R20, false, Works),
    ("gen/heaac_afconvert.m4a", R20, false, Works),
    ("gen/pcm24be_51.caf", R51, false, Works),
    ("gen/alac_51.caf", R51, false, Works),
    ("gen/aac_stereo.caf", R20, false, Works),
    ("gen/sync_51_heaac.m4a", R51, false, Works),
    ("gen/sync_51_alac.m4a", R51, false, Works),
    ("gen/sync_51.ac3", R51, false, Works),
    ("gen/sync_51.ec3", R51, false, Works),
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
    let planes = read_sound(&made.dir);
    if planes.is_empty() {
        return Err("no sound track in the DCP".into());
    }
    Ok(planes)
}

/// The DCP's sound track as planar f32 (empty if it has none).
fn read_sound(dcp: &Path) -> Vec<Vec<f32>> {
    for entry in std::fs::read_dir(dcp).unwrap() {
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
        return planes;
    }
    Vec::new()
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
fn check(ffmpeg: &Path, name: &str, routes: Routes, resampled: bool) -> Result<String, String> {
    let file = corpus_dir().join(name);
    let dir = tempfile::tempdir().unwrap();
    let ours = make_and_read(dir.path(), &file)?;
    let theirs = ffmpeg_decode(ffmpeg, &file, routes.len());
    let mut problems = Vec::new();

    // Length: 10 s at 24 fps is 240 frames of 2000 samples.
    let want = LONGER
        .iter()
        .find(|l| l.0 == name)
        .map_or(SECONDS * RATE, |l| l.1);
    if ours[0].len() != want {
        problems.push(format!("{} samples, not {want}", ours[0].len()));
    }
    // Channel routing: each source channel's tone is strongest in its DCP channel.
    for &(f, src, dcp) in routes {
        let best = (0..ours.len().min(6))
            .max_by(|&a, &b| tone(&ours[a], f).total_cmp(&tone(&ours[b], f)))
            .unwrap();
        if best != dcp || tone(&ours[dcp], f) < 0.01 {
            problems.push(format!(
                "the {f} Hz tone of source channel {src} is in DCP channel {best}, not {dcp}"
            ));
        }
    }
    // Sync: the beep where ffmpeg has it, in every channel that has one.
    let mut offsets = Vec::new();
    for &(f, src, dcp) in routes.iter().filter(|r| r.0 > 100.0) {
        match (beep(&ours[dcp]), beep(&theirs[src])) {
            (Some(a), Some(b)) => offsets.push(a as i64 - b as i64),
            (a, b) => problems.push(format!("{f} Hz channel: beep at {a:?}, ffmpeg {b:?}")),
        }
    }
    // Level and noise against ffmpeg, all routed channels together.
    let n = ours[0].len().min(theirs[0].len());
    let a: Vec<f32> = routes
        .iter()
        .flat_map(|r| ours[r.2][..n].to_vec())
        .collect();
    let b: Vec<f32> = routes
        .iter()
        .flat_map(|r| theirs[r.1][..n].to_vec())
        .collect();
    let db = snr(&a, &b);
    // The onset is where a sample first passes a threshold, so a lossy decoder's noise can move
    // it by one sample without the audio moving: a whole-sample shift of these tones would cost
    // the SNR tens of dB, so past 70 dB a one-sample onset difference is noise.
    let worst = offsets.iter().map(|o| o.abs()).max().unwrap_or(0);
    let allowed = i64::from(resampled || db >= 70.0);
    if worst > allowed {
        problems.push(format!("beep offsets vs ffmpeg {offsets:?} samples"));
    }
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
    for &(name, routes, resampled, status) in FILES {
        if !corpus_dir().join(name).exists() {
            eprintln!("SKIP  {name} (cargo xtask fetch-corpus in ketkino/)");
            continue;
        }
        let gap = match status {
            Works => String::new(),
            Gap(why) => format!("   [known gap, {why}]"),
        };
        match check(&ffmpeg, name, routes, resampled) {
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
    for &(name, routes, resampled, _) in FILES.iter().filter(|f| matches!(f.3, Works)) {
        if !corpus_dir().join(name).exists() {
            eprintln!(
                "SKIPPED: {name} not in the Ketkino corpus (cargo xtask fetch-corpus in ketkino/)"
            );
            continue;
        }
        match check(&ffmpeg, name, routes, resampled) {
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
    for &(name, routes, resampled, status) in FILES {
        let Gap(why) = status else { continue };
        if corpus_dir().join(name).exists() && check(&ffmpeg, name, routes, resampled).is_ok() {
            fixed.push(format!("{name} ({why})"));
        }
    }
    assert!(
        fixed.is_empty(),
        "these now pass: mark them Works in FILES:\n{}",
        fixed.join("\n")
    );
}

// ---------------------------------------------------------------- S1: no silent sound tracks

fn film_with(path: &Path) -> anyhow::Result<Film> {
    let mut film = Film::new("Sound Test");
    film.dcp.content_kind = ContentKind::Test;
    film.dcp.frame_rate = Some(kdcp_core::FrameRate::FPS_24);
    film.isdcf.rating = Some("NR".into());
    let mut c = Content::new(path.to_path_buf());
    examine_content(&mut c, film.audio.channels)?;
    film.content.push(c);
    Ok(film)
}

fn make(film: &Film, dir: &Path) -> anyhow::Result<kdcp_pipeline::MadeDcp> {
    make_dcp(
        film,
        &MakeOptions {
            project_dir: Some(dir.join("project")),
            ..MakeOptions::default()
        },
    )
}

/// Makes `name` in `dir` with ffmpeg: one second of a sine (and a picture, for a movie) with the
/// sound in IMA ADPCM, a codec KDCP doesn't decode. `None` without ffmpeg.
fn adpcm_clip(dir: &Path, name: &str, movie: bool) -> Option<PathBuf> {
    let ffmpeg = require(Tool::Ffmpeg)?;
    let out = dir.join(name);
    let mut cmd = std::process::Command::new(&ffmpeg);
    cmd.args(["-v", "error", "-y"]);
    if movie {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=24:duration=1",
        ]);
    }
    cmd.args([
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
    ]);
    if movie {
        cmd.args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "adpcm_ima_qt",
        ]);
    } else {
        cmd.args(["-c:a", "adpcm_ima_wav"]);
    }
    assert!(
        cmd.arg(&out).status().unwrap().success(),
        "ffmpeg failed on {name}"
    );
    Some(out)
}

/// A sound file we can't decode fails when it's added, with the reason.
#[test]
fn undecodable_sound_files_fail_when_added() {
    let dir = tempfile::tempdir().unwrap();
    let Some(path) = adpcm_clip(dir.path(), "adpcm.wav", false) else {
        return;
    };
    let err = film_with(&path).err().map(|e| format!("{e:#}"));
    eprintln!("adpcm.wav: {err:?}");
    assert!(err.is_some(), "an IMA ADPCM WAV was added");
}

/// A movie whose sound we can't decode is added (its picture is fine), its stream is marked, and
/// make stops before encoding, unless the sound is turned off.
#[test]
fn a_movie_with_undecodable_sound_is_marked_and_make_stops() {
    let dir = tempfile::tempdir().unwrap();
    let Some(clip) = adpcm_clip(dir.path(), "adpcm.mov", true) else {
        return;
    };
    let mut film = film_with(&clip).unwrap();
    let problem = film.content[0].examined.as_ref().unwrap().audio[0]
        .problem
        .clone();
    assert!(problem.is_some(), "the ADPCM stream wasn't marked");
    let err = make(&film, dir.path()).unwrap_err().to_string();
    assert!(err.contains("can't be used"), "{err}");
    film.content[0].audio.use_audio = false;
    make(&film, dir.path()).unwrap();
}

/// Damaged sound is silence of the right length, so sync holds, and make reports it.
#[test]
fn damaged_sound_is_reported_and_keeps_sync() {
    let src = corpus_dir().join("gen/sync_stereo.mp3");
    if !src.exists() {
        eprintln!("SKIPPED: gen/sync_stereo.mp3");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut data = std::fs::read(&src).unwrap();
    // About 3% of the file, well after the beep at 2 s.
    let at = data.len() * 6 / 10;
    let n = data.len() * 3 / 100;
    for b in &mut data[at..at + n] {
        *b ^= 0x5A;
    }
    let bad = dir.path().join("damaged.mp3");
    std::fs::write(&bad, data).unwrap();
    let film = film_with(&bad).unwrap();
    let made = make(&film, dir.path()).unwrap();
    eprintln!(
        "concealed {:.3} s; warnings {:?}",
        made.concealed_audio_seconds, made.warnings
    );
    assert!(
        made.concealed_audio_seconds > 0.1,
        "the damage wasn't counted"
    );
    assert!(
        made.warnings
            .iter()
            .any(|w| w.contains("couldn't be decoded")),
        "{:?}",
        made.warnings
    );
    // Sync: the track is still exactly 10 s long.
    let planes = read_sound(&made.dir);
    assert_eq!(planes[0].len(), SECONDS * RATE);
}

/// A sound file that is all digital silence gets a warning.
#[test]
fn silent_sound_gets_a_warning() {
    let Some(ffmpeg) = require(Tool::Ffmpeg) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("silence.wav");
    assert!(
        std::process::Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-t",
                "1",
                "-c:a",
                "pcm_s24le"
            ])
            .arg(&wav)
            .status()
            .unwrap()
            .success()
    );
    let made = make(&film_with(&wav).unwrap(), dir.path()).unwrap();
    assert!(
        made.warnings.iter().any(|w| w.contains("digital silence")),
        "{:?}",
        made.warnings
    );
}

// ---------------------------------------------------------------- S2: speaker masks, BWF

/// Examine names the layout from the WAV's speaker mask and reads the BWF time reference.
#[test]
fn wav_layout_and_bwf_time_reference_are_examined() {
    for (name, layout) in [
        ("gen/sync_quad.wav", "quad"),
        ("gen/sync_50.wav", "5.0 (back)"),
        ("gen/pcm_s24_71.wav", "7.1"),
    ] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            continue;
        }
        let film = film_with(&path).unwrap();
        let a = &film.content[0].examined.as_ref().unwrap().audio[0];
        assert_eq!(a.layout, layout, "{name}");
    }
    let path = corpus_dir().join("gen/bwf_10h.wav");
    if path.exists() {
        let film = film_with(&path).unwrap();
        let t = film.content[0].examined.as_ref().unwrap().audio[0].time_reference_seconds;
        assert_eq!(t, Some(36_000.0), "10:00:00");
    }
}

// ---------------------------------------------------------------- S6: AC-3 layouts and metadata

/// Every AC-3 `acmod` maps each decoded channel to its DCP speaker, and the stream's dialogue
/// level and Lt/Rt flag reach the examined content.
#[test]
fn ac3_layouts_map_to_their_speakers() {
    // DCP channels: 0 L, 1 R, 2 C, 3 LFE, 4 Ls, 5 Rs.
    for (name, routes, dialnorm, ltrt) in [
        ("gen/ac3_mono.ac3", &[2][..], -31, false),
        ("gen/ac3_ltrt_dialnorm27.ac3", &[0, 1][..], -27, true),
        ("gen/ac3_21.ac3", &[0, 1, 3][..], -31, false),
        ("gen/ac3_30.ac3", &[0, 1, 2][..], -31, false),
        ("gen/ac3_quad.ac3", &[0, 1, 4, 5][..], -31, false),
        ("gen/ac3_51.ac3", &[0, 1, 2, 3, 4, 5][..], -31, false),
        ("gen/ac3_51.mp4", &[0, 1, 2, 3, 4, 5][..], -31, false),
    ] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            eprintln!("skip {name}: not in the corpus");
            continue;
        }
        let film = film_with(&path).unwrap();
        let c = &film.content[0];
        let a = &c.examined.as_ref().unwrap().audio[0];
        assert_eq!(
            (a.dialnorm_db, a.matrix_surround, a.dual_mono),
            (Some(dialnorm), ltrt, false),
            "{name}"
        );
        let m = &c.audio.mapping;
        assert_eq!(m.inputs(), routes.len(), "{name}");
        for (input, &out) in routes.iter().enumerate() {
            let used: Vec<usize> = (0..m.outputs())
                .filter(|&o| m.get(input, o) != 0.0)
                .collect();
            assert_eq!(used, vec![out], "{name}: input {input}");
        }
    }
}

// ---------------------------------------------------------------- S8: every format describes itself

/// Each format: what examining it shows (codec, channels, rate, after decoding its first frame)
/// and where the automatic mapping sends each channel, in a 16-channel DCP (DCP channels: 0 L,
/// 1 R, 2 C, 3 LFE, 4 Ls, 5 Rs, 10 Lrs, 11 Rrs).
#[test]
fn every_format_maps_by_its_layout() {
    const S51: &[usize] = &[0, 1, 2, 3, 4, 5];
    // FFmpeg's 7.1: L R C LFE, back pair, side pair.
    const S71: &[usize] = &[0, 1, 2, 3, 10, 11, 4, 5];
    for (name, codec, rate, routes) in [
        ("gen/sync_stereo.wav", "PCM 24-bit", 48000, &[0, 1][..]),
        ("gen/pcm16_stereo.aiff", "PCM 16-bit", 44100, &[0, 1][..]),
        ("gen/pcm_u8_mono.wav", "PCM 8-bit", 44100, &[2][..]),
        ("gen/sync_51.wav", "PCM 24-bit", 48000, S51),
        ("gen/pcm_s24_71.wav", "PCM 24-bit", 48000, S71),
        ("gen/sync_stereo.mp3", "MP3", 48000, &[0, 1][..]),
        ("gen/sync_51_aac.m4a", "AAC LC", 48000, S51),
        ("gen/aac_71.m4a", "AAC LC", 48000, S71),
        ("gen/heaac_v1_51.m4a", "HE-AAC", 48000, S51),
        ("gen/heaac_v2_stereo.m4a", "HE-AAC v2", 48000, &[0, 1][..]),
        // Implicit HE-AAC: the stream signals 24 kHz until its first frame is decoded.
        ("gen/heaac_v1_adts.aac", "HE-AAC", 48000, &[0, 1][..]),
        ("gen/alac_51.caf", "ALAC", 48000, S51),
        // Mono, despite its name (as ffprobe says too).
        ("gen/flac_stereo.flac", "FLAC", 44100, &[2][..]),
        ("gen/opus_stereo.opus", "Opus", 48000, &[0, 1][..]),
        ("gen/ac3_51.ac3", "AC-3", 48000, S51),
        ("gen/eac3_51_384k.ec3", "E-AC-3", 48000, S51),
        ("gen/eac3_71.mp4", "E-AC-3", 48000, S71),
        ("gen/eac3_71.mkv", "E-AC-3", 48000, S71),
        ("gen/eac3_71.ts", "E-AC-3", 48000, S71),
    ] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            eprintln!("skip {name}: not in the corpus");
            continue;
        }
        let mut c = Content::new(path.clone());
        examine_content(&mut c, 16).unwrap_or_else(|e| panic!("{name}: {e}"));
        let a = &c.examined.as_ref().unwrap().audio[0];
        eprintln!(
            "{name}: {} · {} ch · {} Hz · {}",
            a.codec, a.channels, a.sample_rate, a.layout
        );
        assert_eq!(
            (a.codec.as_str(), a.sample_rate, a.channels as usize),
            (codec, rate, routes.len()),
            "{name}"
        );
        let m = &c.audio.mapping;
        for (input, &out) in routes.iter().enumerate() {
            let used: Vec<usize> = (0..m.outputs())
                .filter(|&o| m.get(input, o) != 0.0)
                .collect();
            assert_eq!(used, vec![out], "{name}: input {input}");
        }
    }
}

// ---------------------------------------------------------------- S9: every format, every verifier

/// One DCP per sound format (black picture, 24 fps, signed), checked by our verifier (what
/// `kdcp verify` runs), ClairMeta and libdcp's `dcpverify`. 7.1 sources go to a 16-channel DCP so
/// the back pair has Lrs/Rrs; the rest to the default 5.1. Slow in a debug build (about 20 DCPs
/// and two external verifiers each), so it runs on request:
/// `cargo test --release -p kdcp-testkit --test sound_inputs -- --ignored --nocapture verifiers`.
#[test]
#[ignore = "slow: makes about 20 DCPs and runs ClairMeta and dcpverify on each"]
fn every_format_passes_the_verifiers() {
    use kdcp_dcp::verify::{Options, Severity, verify};
    use kdcp_testkit::run_tool;

    let clairmeta = require(Tool::ClairMeta).is_some();
    let dcpverify = require(Tool::DcpVerify).is_some();
    let signer = generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))
    .unwrap();
    let mut failures = Vec::new();
    for (name, channels) in [
        ("gen/sync_51.wav", 6),
        ("gen/pcm_s24_71.wav", 16),
        ("gen/pcm16_stereo.aiff", 6),
        ("gen/sync_51_pcm.mov", 6),
        ("gen/pcm24be_51.caf", 6),
        ("gen/sync_stereo.mp3", 6),
        ("gen/sync_stereo_44k.mp3", 6),
        ("gen/sync_51_aac.m4a", 6),
        ("gen/aac_71.m4a", 16),
        ("gen/heaac_v1_51.m4a", 6),
        ("gen/heaac_v2_stereo.m4a", 6),
        ("gen/heaac_v1_adts.aac", 6),
        ("gen/alac_51.caf", 6),
        ("gen/sync_51_alac.m4a", 6),
        ("gen/flac_stereo.flac", 6),
        ("gen/opus_stereo.opus", 6),
        ("gen/sync_51.ac3", 6),
        ("gen/sync_51.ec3", 6),
        ("gen/eac3_71.mp4", 16),
        ("gen/eac3_71.mkv", 16),
        ("gen/eac3_71.ts", 16),
    ] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            eprintln!("skip {name}: not in the corpus");
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut film = Film::new("Sound Test");
        film.dcp.content_kind = ContentKind::Test;
        film.dcp.frame_rate = Some(kdcp_core::FrameRate::FPS_24);
        film.isdcf.rating = Some("NR".into());
        film.audio.channels = channels;
        let mut c = Content::new(path.clone());
        examine_content(&mut c, channels).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        film.content.push(c);
        let made = make_dcp(
            &film,
            &MakeOptions {
                project_dir: Some(dir.path().join("project")),
                signer: Some(&signer),
                ..MakeOptions::default()
            },
        )
        .unwrap_or_else(|e| panic!("{name}: make: {e:#}"));
        let dcp = made.dir.to_str().unwrap();
        // 7.1 sources make a 7.1 DCP (name and MCA), the rest 5.1.
        let field = if channels == 16 { "_71_" } else { "_51_" };
        assert!(dcp.contains(field), "{name}: {dcp}");

        let report = verify(&made.dir, &Options::default());
        let ours: Vec<String> = report
            .findings
            .iter()
            .filter(|i| matches!(i.severity, Severity::Error | Severity::Warning))
            .map(|i| format!("ours: {} {}", i.code, i.message))
            .collect();
        let mut theirs = Vec::new();
        if clairmeta {
            let out = run_tool(
                Tool::ClairMeta,
                &["check", "-type", "dcp", "-format", "json", dcp],
            )
            .unwrap();
            let report: serde_json::Value =
                serde_json::from_str(&out[out.find('{').expect("JSON report")..]).unwrap();
            theirs.extend(
                report["checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|c| c["errors"].as_array().cloned().unwrap_or_default())
                    .filter(|e| matches!(e["criticality"].as_str(), Some("ERROR" | "WARNING")))
                    .map(|e| format!("ClairMeta: {}", e["message"])),
            );
            if !report["valid"].as_bool().unwrap() {
                theirs.push("ClairMeta: not valid".into());
            }
        }
        if dcpverify {
            let out = run_tool(Tool::DcpVerify, &["-q", dcp]).unwrap_or_else(|e| format!("{e:#}"));
            theirs.extend(
                out.lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| format!("dcpverify: {l}")),
            );
        }
        eprintln!(
            "{name}: ours {} · ClairMeta/dcpverify {}",
            if ours.is_empty() { "clean" } else { "ISSUES" },
            if theirs.is_empty() { "clean" } else { "ISSUES" }
        );
        if !ours.is_empty() || !theirs.is_empty() {
            failures.push(format!(
                "{name}:\n  {}",
                [ours, theirs].concat().join("\n  ")
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
