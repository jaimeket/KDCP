//! `ketkino probe` against ffprobe on the corpus (ketkino.md §9 K1 acceptance). Files whose
//! container Ketkino doesn't read yet are listed as pending, not failures.

use ketkino_cli::probe::{probe_file, to_json};
use ketkino_testkit::{Tool, corpus_dir, ffprobe_json, require_tool};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("tmp-")) {
            out.push(p);
        }
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => match s.split_once('/') {
            Some((a, b)) => Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?),
            None => s.parse().ok(),
        },
        _ => None,
    }
}

/// Fields compared exactly (as text) when both sides have them.
const EXACT: &[&str] = &["codec_name", "codec_type", "width", "height", "nb_frames", "sample_rate", "channels", "time_base"];
/// ffprobe leaves colour fields out (or says "unknown") when the file doesn't say, so these are
/// compared only when we report a value.
const COLOUR: &[&str] = &["color_primaries", "color_transfer", "color_space", "color_range"];

fn compare(ours: &Value, theirs: &Value, label: &str, diffs: &mut Vec<String>) {
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        o => o.to_string(),
    };
    // Stills carry no timing or colour tags: we assume 24 fps and sRGB, ffprobe 25 fps and nothing.
    let still = label.starts_with("images/");
    // Raw elementary streams have no time base: for video we assume 1/25, ffmpeg uses 1/1200000;
    // for raw audio (ADTS, AC-3) we count samples, ffmpeg uses 1/90000 or 1/28224000.
    let their_tb = theirs.get("time_base").and_then(Value::as_str);
    let audio = ours.get("codec_type").and_then(Value::as_str) == Some("audio");
    let raw = matches!(their_tb, Some("1/1200000" | "1/14112000")) || (audio && matches!(their_tb, Some("1/90000" | "1/28224000")));
    for &k in EXACT {
        if (raw || still) && k == "time_base" {
            continue;
        }
        // ffprobe's audio nb_frames sometimes counts samples (AIFF); ours counts packets.
        if k == "nb_frames" && ours.get("codec_type").and_then(Value::as_str) == Some("audio") {
            continue;
        }
        if let (Some(a), Some(b)) = (ours.get(k), theirs.get(k))
            && text(a) != text(b)
        {
            diffs.push(format!("{label} {k}: ours {a}, ffprobe {b}"));
        }
    }
    for &k in COLOUR {
        if still {
            break;
        }
        if let Some(a) = ours.get(k) {
            let b = theirs.get(k).map(text).unwrap_or_default();
            // BT.601 can be signalled as either smpte170m or bt470bg.
            let same = text(a) == b || (b == "bt470bg" && text(a) == "smpte170m");
            if !same {
                diffs.push(format!("{label} {k}: ours {a}, ffprobe {b:?}"));
            }
        }
    }
    for (k, tol) in [("duration", 0.02), ("avg_frame_rate", 0.01)] {
        if still {
            break;
        }
        if let (Some(a), Some(b)) = (ours.get(k).and_then(num), theirs.get(k).and_then(num))
            && (a - b).abs() > tol * if k == "avg_frame_rate" { b.abs().max(1.0) } else { 1.0 }
        {
            diffs.push(format!("{label} {k}: ours {a}, ffprobe {b}"));
        }
    }
    // ffprobe writes a missing SAR as 0:1 or leaves it out; 1:1 and 0:1 both mean square here.
    if let Some(a) = ours.get("sample_aspect_ratio").and_then(Value::as_str) {
        let b = theirs.get("sample_aspect_ratio").and_then(Value::as_str).unwrap_or("1:1").replace(':', "/");
        let norm = |s: &str| if s == "0/1" || s == "1/1" { "1/1".to_string() } else { s.to_string() };
        if norm(a) != norm(&b) {
            diffs.push(format!("{label} sample_aspect_ratio: ours {a}, ffprobe {b}"));
        }
    }
}

/// Files whose probe is known to differ from ffprobe, with the KDCP Phase 11 task that fixes
/// them (plan.md). Their differences are listed as pending, not failures. Remove an entry when
/// its task lands.
const KNOWN_DIFFS: &[(&str, &str)] = &[
    ("gen/aac_adts.aac", "by design: ffprobe gives raw ADTS a 1/28224000 time base; ours counts samples"),
    (
        "gen/heaac_v1_adts.aac",
        "by design: implicit HE-AAC in ADTS only shows when decoding; probe gives the 24 kHz core (the decoder puts out 48 kHz), and ffprobe's raw time base is 1/28224000",
    ),
    ("gen/aac_afconvert.m4a", "by design: the duration is the gapless length from iTunSMPB (10 s); ffprobe shows the raw media and trims only when decoding"),
    ("gen/heaac_afconvert.m4a", "by design: the duration is the gapless length from iTunSMPB (10 s); ffprobe shows the raw media and trims only when decoding"),
    ("gen/eac3_71.ts", "S7: E-AC-3 in TS isn't mapped to CodecId::Eac3 with its 7.1 layout yet"),
    ("gen/mp3_free_format.mp3", "ffprobe can't read free-format MP3 (0 Hz, 0 channels); checked against mpg123 instead"),
    ("gen/cover.jpg", "a helper picture for mp3_id3_cover.mp3; still-image defaults (24 fps, sRGB) differ by design"),
    ("gen/mp3_id3_cover.mp3", "by design: ffprobe shows the ID3 cover picture as a video stream; KDCP has no use for it"),
];

#[test]
fn probe_matches_ffprobe_on_the_corpus() {
    require_tool!(Tool::Ffprobe);
    let dir = corpus_dir();
    let mut all = Vec::new();
    files(&dir, &mut all);
    if all.is_empty() {
        eprintln!("SKIPPED: corpus is empty; run `cargo xtask fetch-corpus`");
        return;
    }
    all.sort();
    let (mut checked, mut pending, mut diffs) = (0, Vec::new(), Vec::new());
    for path in &all {
        let name = path.strip_prefix(&dir).unwrap().display().to_string();
        let info = match probe_file(path) {
            Ok(i) => i,
            Err(ketkino_core::Error::Unsupported(m)) => {
                if m.starts_with("unknown ") {
                    continue; // readmes, traces and raw YUV from the conformance zips
                }
                pending.push(format!("{name}: {m}"));
                continue;
            }
            Err(e) => {
                // Truncated files in the nasty set must fail cleanly, never panic.
                if !name.starts_with("nasty/") {
                    diffs.push(format!("{name}: {e}"));
                }
                continue;
            }
        };
        let Ok(theirs) = ffprobe_json(path) else { continue };
        if let Some((_, why)) = KNOWN_DIFFS.iter().find(|(f, _)| name.starts_with(f)) {
            pending.push(format!("{name}: {why}"));
            continue;
        }
        let ours = to_json(&info);
        let (ours_streams, their_streams) = (ours["streams"].as_array().unwrap(), theirs["streams"].as_array().unwrap());
        if ours_streams.len() != their_streams.len() {
            diffs.push(format!("{name}: {} streams, ffprobe {}", ours_streams.len(), their_streams.len()));
            continue;
        }
        for (i, (a, b)) in ours_streams.iter().zip(their_streams).enumerate() {
            compare(a, b, &format!("{name} #{i}"), &mut diffs);
        }
        checked += 1;
    }
    eprintln!("probe oracle: {checked} files compared, {} pending", pending.len());
    for p in &pending {
        eprintln!("  pending {p}");
    }
    assert!(diffs.is_empty(), "probe differs from ffprobe:\n{}", diffs.join("\n"));
    assert!(checked > 0, "nothing was compared");
}
