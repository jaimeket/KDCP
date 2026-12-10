//! Test-only helpers. FFmpeg, ffprobe and MediaInfo are used here as **oracles** and never linked
//! into Ketkino (ketkino.md §3, §8).
//!
//! Lookup order for each tool: `KETKINO_<TOOL>` env var, `PATH`, then `/opt/homebrew/bin` and
//! `/usr/local/bin`. A missing tool makes [`require_tool!`] skip the test with a `SKIPPED:` line,
//! or fail it when `KETKINO_REQUIRE_ORACLES=1`.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Ffmpeg,
    Ffprobe,
    Mediainfo,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
            Tool::Mediainfo => "mediainfo",
        }
    }

    pub fn env_var(self) -> String {
        format!("KETKINO_{}", self.name().to_ascii_uppercase())
    }

    /// Finds the tool, or `None`. An env var that points at a missing file is treated as absent.
    pub fn find(self) -> Option<PathBuf> {
        let is_file = |p: &Path| p.is_file();
        if let Some(p) = std::env::var_os(self.env_var()).map(PathBuf::from)
            && is_file(&p)
        {
            return Some(p);
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let extra = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
        std::env::split_paths(&path).chain(extra).map(|d| d.join(self.name())).find(|p| is_file(p))
    }

    /// The tool's path, or a skip/fail per `KETKINO_REQUIRE_ORACLES`.
    pub fn or_skip(self, context: &str) -> Option<PathBuf> {
        let found = self.find();
        if found.is_none() {
            let msg = format!("{context}: {} not found (set {} or put it on PATH)", self.name(), self.env_var());
            if oracles_required() {
                panic!("{msg}");
            }
            eprintln!("SKIPPED: {msg}");
        }
        found
    }
}

pub fn oracles_required() -> bool {
    std::env::var("KETKINO_REQUIRE_ORACLES").is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
}

/// `let ff = require_tool!(Tool::Ffmpeg);` returns the path, or returns from the test.
#[macro_export]
macro_rules! require_tool {
    ($tool:expr) => {
        match $tool.or_skip(concat!(module_path!(), ":", line!())) {
            Some(p) => p,
            None => return,
        }
    };
}

/// `ffprobe -show_format -show_streams -of json`.
pub fn ffprobe_json(file: &Path) -> Result<serde_json::Value, String> {
    let ffprobe = Tool::Ffprobe.find().ok_or("ffprobe not found")?;
    let out = Command::new(ffprobe).args(["-v", "error", "-show_format", "-show_streams", "-of", "json"]).arg(file).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

/// Decodes `file` with ffmpeg to raw bytes in `pix_fmt` (first video stream), for frame oracles.
pub fn ffmpeg_rawvideo(file: &Path, pix_fmt: &str, frames: Option<u32>) -> Result<Vec<u8>, String> {
    let ffmpeg = Tool::Ffmpeg.find().ok_or("ffmpeg not found")?;
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-i"]).arg(file).args(["-map", "0:v:0", "-an", "-fps_mode", "passthrough"]);
    if let Some(n) = frames {
        cmd.args(["-frames:v", &n.to_string()]);
    }
    let out = cmd.args(["-f", "rawvideo", "-pix_fmt", pix_fmt, "-"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(out.stdout)
}

/// Like [`ffmpeg_rawvideo`], with an ffmpeg video filter chain applied before the pixel format.
pub fn ffmpeg_rawvideo_vf(file: &Path, vf: &str, pix_fmt: &str, frames: Option<u32>) -> Result<Vec<u8>, String> {
    let ffmpeg = Tool::Ffmpeg.find().ok_or("ffmpeg not found")?;
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-i"]).arg(file).args(["-map", "0:v:0", "-an", "-fps_mode", "passthrough", "-vf", vf]);
    if let Some(n) = frames {
        cmd.args(["-frames:v", &n.to_string()]);
    }
    let out = cmd.args(["-f", "rawvideo", "-pix_fmt", pix_fmt, "-"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(out.stdout)
}

/// Decodes the first audio stream with ffmpeg to raw interleaved samples (`s16le`, `s24le`, ...).
pub fn ffmpeg_rawaudio(file: &Path, sample_fmt: &str) -> Result<Vec<u8>, String> {
    ffmpeg_rawaudio_nth(file, 0, sample_fmt)
}

/// Like [`ffmpeg_rawaudio`] for the `n`th audio stream.
pub fn ffmpeg_rawaudio_nth(file: &Path, n: usize, sample_fmt: &str) -> Result<Vec<u8>, String> {
    ffmpeg_rawaudio_with(file, &[], n, sample_fmt)
}

/// Like [`ffmpeg_rawaudio_nth`], with decoder options before the input (`-drc_scale 0`).
pub fn ffmpeg_rawaudio_with(file: &Path, input_opts: &[&str], n: usize, sample_fmt: &str) -> Result<Vec<u8>, String> {
    let ffmpeg = Tool::Ffmpeg.find().ok_or("ffmpeg not found")?;
    let out = Command::new(ffmpeg)
        .args(["-v", "error"])
        .args(input_opts)
        .arg("-i")
        .arg(file)
        .args(["-map", &format!("0:a:{n}"), "-vn", "-f", sample_fmt, "-acodec", &format!("pcm_{sample_fmt}"), "-"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(out.stdout)
}

/// Peak signal-to-noise ratio in dB between two equal-length 8-bit buffers; `f64::INFINITY` if
/// they're identical.
pub fn psnr_u8(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len(), "psnr: length mismatch");
    let sse: u64 = a.iter().zip(b).map(|(&x, &y)| (x as i32 - y as i32).pow(2) as u64).sum();
    if sse == 0 {
        return f64::INFINITY;
    }
    let mse = sse as f64 / a.len() as f64;
    10.0 * (255.0f64 * 255.0 / mse).log10()
}

/// Signal-to-noise ratio in dB of `ours` against the reference `theirs`, both little-endian `f32`
/// buffers compared over their common length; `f64::INFINITY` if identical.
pub fn snr_f32le(ours: &[u8], theirs: &[u8]) -> f64 {
    let (mut sig, mut noise) = (0f64, 0f64);
    for (a, b) in ours.as_chunks::<4>().0.iter().zip(theirs.as_chunks::<4>().0) {
        let (a, b) = (f32::from_le_bytes(*a) as f64, f32::from_le_bytes(*b) as f64);
        sig += b * b;
        noise += (a - b) * (a - b);
    }
    if noise == 0.0 { f64::INFINITY } else { 10.0 * (sig / noise).log10() }
}

/// Same for 16-bit samples with the given peak (e.g. 1023 for 10-bit).
pub fn psnr_u16(a: &[u16], b: &[u16], peak: u32) -> f64 {
    assert_eq!(a.len(), b.len(), "psnr: length mismatch");
    let sse: u64 = a.iter().zip(b).map(|(&x, &y)| (x as i64 - y as i64).pow(2) as u64).sum();
    if sse == 0 {
        return f64::INFINITY;
    }
    let mse = sse as f64 / a.len() as f64;
    10.0 * ((peak as f64).powi(2) / mse).log10()
}

/// The corpus directory (`KETKINO_CORPUS`, else `~/.local/kdcp-tools/ketkino-corpus`).
/// What AVFoundation (the engine of QuickTime Player) says about each file: one line per file,
/// `name: playable=true duration=2.000 tracks=[vide:avc1 prim=... trc=..., soun:aac ]`. macOS only:
/// `None` elsewhere or without `swiftc`. The helper is compiled once into the temp directory.
pub fn avfoundation_probe(files: &[&Path]) -> Option<Vec<String>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let bin = std::env::temp_dir().join("ketkino-avprobe");
    if !bin.exists() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/avprobe.swift");
        let tmp = bin.with_extension(format!("{}", std::process::id()));
        let ok = Command::new("swiftc").arg("-O").arg(&src).arg("-o").arg(&tmp).status().ok()?.success();
        if !ok {
            return None;
        }
        // another test process may have won the race; either binary is the same
        std::fs::rename(&tmp, &bin).ok()?;
    }
    let out = Command::new(&bin).args(files).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
}

pub fn corpus_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("KETKINO_CORPUS") {
        return PathBuf::from(p);
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/kdcp-tools/ketkino-corpus")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psnr_identical_and_known() {
        assert_eq!(psnr_u8(&[1, 2, 3], &[1, 2, 3]), f64::INFINITY);
        // Every sample off by 1: 10·log10(255²) = 48.13 dB.
        assert!((psnr_u8(&[10; 16], &[11; 16]) - 48.1308).abs() < 1e-3);
        assert!((psnr_u16(&[100; 4], &[101; 4], 1023) - 60.2).abs() < 0.1);
    }

    #[test]
    fn ffprobe_oracle_reads_a_generated_file() {
        let ffprobe = require_tool!(Tool::Ffprobe);
        let ffmpeg = require_tool!(Tool::Ffmpeg);
        let p = std::env::temp_dir().join(format!("ketkino-tk-{}.mp4", std::process::id()));
        let ok = Command::new(ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=64x48:rate=25:duration=0.4", "-pix_fmt", "yuv420p"])
            .arg(&p)
            .status()
            .unwrap()
            .success();
        assert!(ok && ffprobe.is_file());
        let j = ffprobe_json(&p).unwrap();
        assert_eq!(j["streams"][0]["width"], 64);
        let raw = ffmpeg_rawvideo(&p, "yuv420p", None).unwrap();
        assert_eq!(raw.len(), 64 * 48 * 3 / 2 * 10);
        std::fs::remove_file(&p).unwrap();
    }
}
