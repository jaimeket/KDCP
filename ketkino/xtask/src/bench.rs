//! `cargo xtask bench`: FFmpeg decode speed on the corpus's bench set, written to
//! `docs/performance.md`. (Ketkino's own decoders join in once demuxing lands in K1.)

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
        let _ = writeln!(rows, "| {} | {frames} | {best:.3} | {:.1} |", e.name, frames as f64 / best);
        println!("{:32} {frames:5} frames  {:7.1} fps", e.name, frames as f64 / best);
    }
    let mut doc = String::from("# Ketkino performance\n\nWritten by `cargo xtask bench`. Don't edit by hand.\n\n");
    let _ = writeln!(doc, "- Decoder: `{version}`, all threads, output discarded (`-f null`); best of {runs} runs, wall clock");
    doc.push_str("- Each run includes process start-up (about 50 ms), so short clips read a little low\n\n");
    doc.push_str("| File | Frames | Seconds | FFmpeg fps |\n|---|---|---|---|\n");
    doc.push_str(&rows);
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/performance.md");
    std::fs::write(out, doc).map_err(|e| e.to_string())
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
