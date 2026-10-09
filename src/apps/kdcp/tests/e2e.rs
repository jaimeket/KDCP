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

/// KDMs from the command line: certs → kdm → parse/decrypt, and dkdm → kdm --dkdm.
#[test]
fn cli_makes_kdms_and_dkdms() {
    use kdcp_core::Timestamp;
    use kdcp_crypto::PrivateKey;
    use kdcp_kdm::Kdm;
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let clip = kdcp_testkit::generate_clip(
        dir.path(),
        "c.mov",
        &kdcp_testkit::ClipSpec {
            seconds: 1.0,
            ..Default::default()
        },
    )
    .unwrap();
    let project = dir.path().join("p");
    let p = project.to_str().unwrap();
    kdcp(&config, &["new", p, "--name", "Kdm Cli"]);
    kdcp(&config, &["add", p, clip.to_str().unwrap()]);
    kdcp(
        &config,
        &["set", p, "dcp.encrypted=true", "dcp.content_kind=test"],
    );
    kdcp(&config, &["make", p]);

    // A screen certificate (here: the player's own, exported) → one KDM file.
    let cert = dir.path().join("screen.pem");
    kdcp(&config, &["certs", "export", "-o", cert.to_str().unwrap()]);
    let kdm_path = dir.path().join("k.xml");
    let out = kdcp(
        &config,
        &[
            "kdm",
            "--project",
            p,
            "--cert",
            cert.to_str().unwrap(),
            "--to",
            "+1w",
            "-o",
            kdm_path.to_str().unwrap(),
        ],
    );
    assert!(out.contains("1 KDM(s)"), "{out}");
    let player_key = PrivateKey::from_pem(
        &std::fs::read_to_string(config.join("certs/player-key.pem")).unwrap(),
    )
    .unwrap();
    let kdm = Kdm::parse(&std::fs::read_to_string(&kdm_path).unwrap()).unwrap();
    assert_eq!(kdm.decrypt(&player_key).unwrap().len(), 2);
    let player_cert = kdcp_crypto::CertificateChain::from_pem(
        &std::fs::read_to_string(config.join("certs/player-chain.pem")).unwrap(),
    )
    .unwrap();
    kdm.validate(player_cert.leaf(), None, Timestamp::now())
        .unwrap();

    // A DKDM, then a KDM from it (with a zip output), unlock the same keys.
    let dkdm = dir.path().join("d.xml");
    kdcp(
        &config,
        &["dkdm", "--project", p, "-o", dkdm.to_str().unwrap()],
    );
    let zips = dir.path().join("zips");
    kdcp(
        &config,
        &[
            "kdm",
            "--dkdm",
            dkdm.to_str().unwrap(),
            "--cert",
            cert.to_str().unwrap(),
            "--to",
            "+1w",
            "--zip",
            "-o",
            zips.to_str().unwrap(),
        ],
    );
    let zip = std::fs::read_dir(&zips)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
    assert_eq!(archive.len(), 1);
    let mut xml = String::new();
    std::io::Read::read_to_string(&mut archive.by_index(0).unwrap(), &mut xml).unwrap();
    assert_eq!(
        Kdm::parse(&xml).unwrap().decrypt(&player_key).unwrap(),
        kdm.decrypt(&player_key).unwrap()
    );

    // Errors are explained.
    let bad = Command::new(env!("CARGO_BIN_EXE_kdcp"))
        .args([
            "kdm",
            "--project",
            p,
            "--cert",
            cert.to_str().unwrap(),
            "--from",
            "+2d",
            "--to",
            "+1d",
        ])
        .env("KDCP_CONFIG_DIR", &config)
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("ends before it starts"));
}
