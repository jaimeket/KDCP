//! Test helpers shared across KDCP crates: test-media generators and external "oracle" tools.
//!
//! Tools are found through environment variables first (set for this repo in
//! `src/.cargo/config.toml`, pointing at the native Homebrew on Apple Silicon), then `PATH`.
//! Tests that need a missing tool should call [`require`] and return early, so the suite still
//! passes on machines without them (plan §9, oracle tests).

pub mod dcp;
pub mod fixtures;
pub mod iab;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};

/// An external program used to generate or check media.
#[derive(Clone, Copy, Debug)]
pub enum Tool {
    Ffmpeg,
    OpjDecompress,
    AsdcpWrap,
    AsdcpUnwrap,
    AsdcpInfo,
    Klvwalk,
    /// Wrapper script that runs ClairMeta with the other tools on its PATH.
    ClairMeta,
    Xmlsec1,
    /// libdcp's verifier, shipped inside DCP-o-matic's Verifier app.
    DcpVerify,
    As02Info,
    As02Unwrap,
    /// Wrapper script around Netflix Photon's IMF package analyser.
    Photon,
}

impl Tool {
    fn env_var(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "KDCP_FFMPEG",
            Tool::OpjDecompress => "KDCP_OPJ_DECOMPRESS",
            Tool::AsdcpWrap => "KDCP_ASDCP_WRAP",
            Tool::AsdcpUnwrap => "KDCP_ASDCP_UNWRAP",
            Tool::AsdcpInfo => "KDCP_ASDCP_INFO",
            Tool::Klvwalk => "KDCP_KLVWALK",
            Tool::ClairMeta => "KDCP_CLAIRMETA",
            Tool::Xmlsec1 => "KDCP_XMLSEC1",
            Tool::DcpVerify => "KDCP_DCPVERIFY",
            Tool::As02Info => "KDCP_AS02_INFO",
            Tool::As02Unwrap => "KDCP_AS02_UNWRAP",
            Tool::Photon => "KDCP_PHOTON",
        }
    }

    fn default_name(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "ffmpeg",
            Tool::OpjDecompress => "opj_decompress",
            Tool::AsdcpWrap => "asdcp-wrap",
            Tool::AsdcpUnwrap => "asdcp-unwrap",
            Tool::AsdcpInfo => "asdcp-info",
            Tool::Klvwalk => "klvwalk",
            Tool::ClairMeta => "kdcp-clairmeta",
            Tool::Xmlsec1 => "xmlsec1",
            Tool::DcpVerify => "dcpomatic2_verify_cli",
            Tool::As02Info => "as-02-info",
            Tool::As02Unwrap => "as-02-unwrap",
            Tool::Photon => "kdcp-photon",
        }
    }

    /// The tool's path, if it can be found.
    pub fn path(self) -> Option<PathBuf> {
        if let Some(p) = std::env::var_os(self.env_var()).map(PathBuf::from)
            && p.is_file()
        {
            return Some(p);
        }
        let name = self.default_name();
        // Tools we build ourselves (asdcplib, the ClairMeta wrapper) live in
        // ~/.local/kdcp-tools/bin; see plan.md §6.
        let local = std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/kdcp-tools/bin"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        local
            .into_iter()
            .chain(std::env::split_paths(&path))
            .chain([
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/Applications/DCP-o-matic 2 Verifier.app/Contents/MacOS"),
            ])
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    }
}

/// Returns the tool's path, or prints why the calling test is being skipped.
pub fn require(tool: Tool) -> Option<PathBuf> {
    let path = tool.path();
    if path.is_none() {
        eprintln!(
            "skipping: {} not found (set {})",
            tool.default_name(),
            tool.env_var()
        );
    }
    path
}

/// Runs a tool and returns its stdout; fails with its stderr if it exits non-zero.
pub fn run_tool(tool: Tool, args: &[&str]) -> anyhow::Result<String> {
    let program = tool
        .path()
        .with_context(|| format!("{} not found", tool.default_name()))?;
    let out = Command::new(&program)
        .args(args)
        .output()
        .with_context(|| format!("running {}", program.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        bail!(
            "{} failed: {}{}",
            program.display(),
            stdout,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(stdout)
}

fn run(program: &Path, args: &[&str]) -> anyhow::Result<()> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {}", program.display()))?;
    if !out.status.success() {
        bail!(
            "{} failed: {}",
            program.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

/// What test clip to generate.
#[derive(Clone, Debug)]
pub struct ClipSpec {
    pub width: u32,
    pub height: u32,
    /// FFmpeg rate string, e.g. "25" or "24000/1001".
    pub frame_rate: String,
    pub seconds: f64,
    /// `None` for a silent clip; otherwise a tone on each channel (1 kHz, 2 kHz, …).
    pub audio_channels: Option<u32>,
    pub audio_rate: u32,
    /// FFmpeg video source; `testsrc2` (bars, moving pattern, frame counter) by default.
    pub source: String,
    /// An FFmpeg filter applied to the video source before the colour conversion.
    pub video_filter: Option<String>,
    /// A complete lavfi audio source (e.g. `aevalsrc=…`) used instead of the sine tones.
    pub audio_lavfi: Option<String>,
}

impl Default for ClipSpec {
    fn default() -> Self {
        ClipSpec {
            width: 1920,
            height: 1080,
            frame_rate: "25".into(),
            seconds: 2.0,
            audio_channels: Some(2),
            audio_rate: 48_000,
            source: "testsrc2".into(),
            video_filter: None,
            audio_lavfi: None,
        }
    }
}

/// Writes an H.264 (BT.709, limited range) + PCM `.mov` clip to `dir` and returns its path.
pub fn generate_clip(dir: &Path, name: &str, spec: &ClipSpec) -> anyhow::Result<PathBuf> {
    let ffmpeg = Tool::Ffmpeg.path().context("ffmpeg not found")?;
    let out = dir.join(name);
    // `testsrc2` takes options after `=`; `color=c=red` already has some, so append with `:`.
    let sep = if spec.source.contains('=') { ':' } else { '=' };
    let video = format!(
        "{}{sep}size={}x{}:rate={}:duration={}",
        spec.source, spec.width, spec.height, spec.frame_rate, spec.seconds
    );
    let mut args: Vec<String> = vec![
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        &video,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if let Some(src) = &spec.audio_lavfi {
        args.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            src.clone(),
            "-map".into(),
            "0:v".into(),
            "-map".into(),
            "1:a".into(),
            "-c:a".into(),
            "pcm_s24le".into(),
        ]);
    } else if let Some(ch) = spec.audio_channels {
        // One sine per channel at a distinct frequency, merged into one multichannel stream.
        for c in 0..ch {
            args.extend([
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                format!(
                    "sine=frequency={}:sample_rate={}:duration={}",
                    1000 * (c + 1),
                    spec.audio_rate,
                    spec.seconds
                ),
            ]);
        }
        let inputs: String = (1..=ch).map(|i| format!("[{i}:a]")).collect();
        args.extend([
            "-filter_complex".into(),
            format!("{inputs}amerge=inputs={ch}[a]"),
            "-map".into(),
            "0:v".into(),
            "-map".into(),
            "[a]".into(),
            "-c:a".into(),
            "pcm_s24le".into(),
        ]);
    }
    args.extend(
        [
            // Convert from RGB with an explicit BT.709 matrix. Without this, sources such as
            // `color` emit BT.601 YUV that the tags below would mislabel as BT.709.
            "-vf",
            "format=gbrp,scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int,format=yuv420p",
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12",
            "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-color_range", "tv",
        ]
        .map(String::from),
    );
    if let Some(f) = &spec.video_filter {
        let i = args.iter().position(|a| a == "-vf").expect("-vf present");
        args[i + 1] = format!("{f},{}", args[i + 1]);
    }
    args.push(out.to_string_lossy().into_owned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run(&ffmpeg, &refs)?;
    Ok(out)
}

/// Decodes a `.j2c` codestream with OpenJPEG's command-line tool, as an independent check.
///
/// Returns the samples planar (all X, then all Y, then all Z), one `u16` per sample.
pub fn opj_decompress(j2c: &Path, out_dir: &Path) -> anyhow::Result<Vec<u16>> {
    let tool = Tool::OpjDecompress
        .path()
        .context("opj_decompress not found")?;
    let stem = j2c.file_stem().and_then(|s| s.to_str()).unwrap_or("frame");
    let out = out_dir.join(format!("{stem}.rawl")); // raw, little-endian, planar
    run(
        &tool,
        &[
            "-i",
            &j2c.to_string_lossy(),
            "-o",
            &out.to_string_lossy(),
            "-quiet",
        ],
    )?;
    let bytes = std::fs::read(&out)?;
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect())
}
