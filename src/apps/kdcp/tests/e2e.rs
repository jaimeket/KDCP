//! Phase 3 acceptance, through the real binary: `kdcp new` → `add` → `set` → `make` on a 10 s
//! 1920×1080 25 fps H.264 + stereo AAC file gives DCPs that verify and pass ClairMeta, for
//! Flat 2K 24 fps, 4K, and encrypted variants.
//!
//! Slow (about a minute), so ignored by default: `cargo test --release -p kdcp --test e2e --
//! --ignored`.

use std::path::Path;
use std::process::Command;

use kdcp_testkit::{Tool, require, run_tool};

fn kdcp(config: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_kdcp"))
        .args(args)
        .env("KDCP_CONFIG_DIR", config)
        .output()
        .expect("run kdcp");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "kdcp {args:?} failed:\n{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
}

fn h264_aac_clip(dir: &Path) -> std::path::PathBuf {
    let ffmpeg = Tool::Ffmpeg.path().expect("ffmpeg");
    let out = dir.join("clip.mp4");
    let status = Command::new(ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1920x1080:rate=25:duration=10",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=10"])
        .args(["-f", "lavfi", "-i", "sine=frequency=880:duration=10"])
        .args([
            "-filter_complex",
            "[1:a][2:a]amerge=inputs=2[a]",
            "-map",
            "0:v",
            "-map",
            "[a]",
        ])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ])
        .args(["-c:a", "aac", "-b:a", "192k"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    out
}

fn clairmeta_ok(dcp: &Path) {
    if require(Tool::ClairMeta).is_none() {
        return;
    }
    let out = run_tool(
        Tool::ClairMeta,
        &[
            "check",
            "-type",
            "dcp",
            "-format",
            "json",
            dcp.to_str().unwrap(),
        ],
    )
    .unwrap();
    let report: serde_json::Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    assert!(report["valid"].as_bool().unwrap(), "ClairMeta: {out}");
}

#[test]
#[ignore = "slow end-to-end test; run with --ignored"]
fn new_add_make_variants() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let clip = h264_aac_clip(dir.path());
    let variants: [(&str, &[&str]); 3] = [
        ("flat2k", &[]),
        (
            "fourk",
            &[
                "dcp.resolution=4k",
                "dcp.container=scope",
                "content.0.video.fit=fill",
            ],
        ),
        ("encrypted", &["dcp.encrypted=true"]),
    ];
    for (name, extra) in variants {
        let project = dir.path().join(name);
        let p = project.to_str().unwrap();
        kdcp(&config, &["new", p, "--name", "E2E Test"]);
        kdcp(&config, &["add", p, clip.to_str().unwrap()]);
        let mut set = vec!["set", p, "dcp.content_kind=test", "dcp.frame_rate=24"];
        set.extend_from_slice(extra);
        kdcp(&config, &set);
        let made = kdcp(&config, &["make", p]);
        assert!(made.contains("250 frames"), "{name}: {made}");
        let out_dir = std::fs::read_dir(&project)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.is_dir()
                    && p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("E2E-TEST")
            })
            .expect("DCP folder");
        let verify = kdcp(&config, &["verify", out_dir.to_str().unwrap()]);
        assert!(verify.contains("OK"), "{name}: {verify}");
        let info = kdcp(&config, &["info", out_dir.to_str().unwrap()]);
        assert!(info.contains("@ 24/1"), "{name}: {info}");
        if name == "encrypted" {
            assert!(info.contains("encrypted"), "{info}");
            assert!(project.join("keys.kdcp").exists());
        }
        clairmeta_ok(&out_dir);
    }
}
