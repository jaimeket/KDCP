//! `cargo xtask bench`: FFmpeg and Ketkino decode speed on the corpus's bench set, written to
//! `docs/performance.md`.

use crate::corpus;
use ketkino_testkit::{Tool, corpus_dir};
use std::fmt::Write as _;
use std::process::Command;
use std::time::Instant;

pub fn run(args: &[String]) -> Result<(), String> {
    let runs: usize = match args {
        [flag, n] if flag == "--runs" => n.parse().map_err(|_| "bad --runs")?,
        [] => 3,
        _ => return Err("usage: cargo xtask bench [--runs N]".into()),
    };
    let ffmpeg = Tool::Ffmpeg.find().ok_or("ffmpeg not found")?;
    let version = Command::new(&ffmpeg).arg("-version").output().map_err(|e| e.to_string())?;
    let version = String::from_utf8_lossy(&version.stdout).lines().next().unwrap_or("").to_string();
    let dir = corpus_dir();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let built = Command::new("cargo").args(["build", "--release", "-q", "-p", "ketkino-cli"]).current_dir(&root).status().map_err(|e| e.to_string())?;
    if !built.success() {
        return Err("building ketkino-cli failed".into());
    }
    let ketkino = root.join("target/release/ketkino");
    let mut rows = String::new();
    for e in corpus::load()?.iter().filter(|e| e.bench) {
        let path = e.path(&dir);
        if !path.exists() {
            return Err(format!("{} missing; run `cargo xtask fetch-corpus`", e.name));
        }
        let (mut best, mut frames) = (f64::MAX, 0u64);
        for _ in 0..runs {
            let t = Instant::now();
            let out = Command::new(&ffmpeg)
                .args(["-v", "error", "-stats", "-i"])
                .arg(&path)
                .args(["-map", "0:v:0", "-an", "-f", "null", "-"])
                .output()
                .map_err(|e| e.to_string())?;
            let secs = t.elapsed().as_secs_f64();
            if !out.status.success() {
                return Err(format!("{}: {}", e.name, String::from_utf8_lossy(&out.stderr)));
            }
            frames = last_frame_count(&String::from_utf8_lossy(&out.stderr)).unwrap_or(0);
            best = best.min(secs);
        }
        let ours = (0..runs).filter_map(|_| ketkino_decode_fps(&ketkino, &path)).fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b))));
        let ffmpeg_fps = frames as f64 / best;
        let (ours_cell, ratio) = match ours {
            Some(f) => (format!("{f:.1}"), format!("{:.2}", f / ffmpeg_fps)),
            None => ("n/a".to_string(), "".to_string()),
        };
        let _ = writeln!(rows, "| {} | {frames} | {ffmpeg_fps:.1} | {ours_cell} | {ratio} |", e.name);
        println!("{:32} {frames:5} frames  ffmpeg {ffmpeg_fps:7.1} fps  ketkino {ours_cell:>7} fps", e.name);
    }
    let mut doc = String::from("# Ketkino performance\n\nWritten by `cargo xtask bench`. Don't edit by hand.\n\n");
    let _ = writeln!(doc, "- Decoder: `{version}`, all threads, output discarded (`-f null`); best of {runs} runs, wall clock");
    doc.push_str("- Ketkino: `ketkino decode` (release build, software decoders, all cores), wall time of the whole process, output discarded\n");
    doc.push_str("- Each run includes process start-up, so short clips read a little low; `n/a` means Ketkino has no decoder for the stream\n\n");
    doc.push_str("| File | Frames | FFmpeg fps | Ketkino fps | Ketkino / FFmpeg |\n|---|---|---|---|---|\n");
    doc.push_str(&rows);
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/performance.md");
    std::fs::write(out, doc).map_err(|e| e.to_string())
}

/// Runs `ketkino decode` and returns frames per second of wall time, process start-up included
/// (the same way FFmpeg is timed).
fn ketkino_decode_fps(ketkino: &std::path::Path, file: &std::path::Path) -> Option<f64> {
    let t = Instant::now();
    let out = Command::new(ketkino).arg("decode").arg(file).output().ok()?;
    let secs = t.elapsed().as_secs_f64();
    if !out.status.success() {
        return None;
    }
    // "120 frames in 0.418 s (287.2 fps)"
    let frames: f64 = String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.parse().ok()?;
    Some(frames / secs)
}

/// ffmpeg's `-stats` line ends with `frame=  120 fps=...`; take the last one.
fn last_frame_count(stderr: &str) -> Option<u64> {
    stderr.rsplit("frame=").next()?.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::last_frame_count;

    #[test]
    fn parses_stats_lines() {
        assert_eq!(last_frame_count("frame=   10 fps=0.0 q=-0.0\rframe=  120 fps=99 q=-0.0 Lsize=N/A"), Some(120));
        assert_eq!(last_frame_count("nothing"), None);
    }
}
