//! Developer tasks. Run from `src/` as `cargo xtask <task>`.
//!
//! - `ci`: format check, clippy with warnings denied, and the full test suite.
//! - `icons`: generates the app icon set from `assets/brand/kdcp-icon.svg` (plan §2.5).

mod icons;
mod package;

use std::process::Command;

use anyhow::{Context, bail};

fn main() -> anyhow::Result<()> {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("ci") => ci(),
        Some("icons") => icons::run(),
        Some("ffmpeg") => package::ffmpeg(),
        Some("package") => package::package(),
        _ => {
            eprintln!(
                "usage: cargo xtask <task>\n\ntasks:\n  ci     fmt check, clippy, tests\n  icons  regenerate assets/brand/generated and kdcp-mark.svg\n  ffmpeg build the LGPL FFmpeg that KDCP.app bundles\n  package build dist/KDCP.app and a .dmg"
            );
            bail!("unknown or missing task")
        }
    }
}

fn ci() -> anyhow::Result<()> {
    cargo(&["fmt", "--all", "--check"])?;
    cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ])?;
    cargo(&["test", "--workspace"])?;
    eprintln!("xtask ci: all checks passed");
    Ok(())
}

fn cargo(args: &[&str]) -> anyhow::Result<()> {
    eprintln!("$ cargo {}", args.join(" "));
    let status = Command::new(env!("CARGO"))
        .args(args)
        .status()
        .with_context(|| format!("failed to run cargo {}", args[0]))?;
    if !status.success() {
        bail!("cargo {} failed ({status})", args[0]);
    }
    Ok(())
}
