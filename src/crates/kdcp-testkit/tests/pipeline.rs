//! Phase 3: real media → `kdcp_pipeline::make_dcp` → DCPs that our verifier, ClairMeta and
//! dcpverify accept; re-making reuses the frame cache.

use std::path::Path;

use kdcp_core::Timestamp;
use kdcp_crypto::{ChainSpec, Signer, generate_chain};
use kdcp_dcp::cpl::ContentKind;
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::{MakeOptions, make_dcp};
use kdcp_project::{Container, Content, Film, ReelMode, Resolution};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, require, run_tool};

fn signer() -> Signer {
    generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))
    .unwrap()
}

/// A film with one examined clip (25 fps HD, stereo) in a 24 fps DCP.
fn film_with_clip(dir: &Path, seconds: f64) -> Option<Film> {
    require(Tool::Ffmpeg)?;
    let clip = generate_clip(
        dir,
        "clip.mov",
        &ClipSpec {
            seconds,
            ..ClipSpec::default()
        },
    )
    .unwrap();
    let mut film = Film::new("Pipeline Test");
    film.dcp.content_kind = ContentKind::Test;
    film.dcp.frame_rate = Some(kdcp_core::FrameRate::FPS_24);
    film.isdcf.rating = Some("NR".into());
    let mut c = Content::new(clip);
    examine_content(&mut c, film.audio.channels).unwrap();
    film.content.push(c);
    Some(film)
}

fn oracles(dcp: &Path) {
    if require(Tool::ClairMeta).is_some() {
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
        let report: serde_json::Value =
            serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
        let problems: Vec<String> = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["errors"].as_array().cloned().unwrap_or_default())
            .filter(|e| matches!(e["criticality"].as_str(), Some("ERROR" | "WARNING")))
            .map(|e| e["message"].to_string())
            .collect();
        assert!(
            report["valid"].as_bool().unwrap() && problems.is_empty(),
            "ClairMeta: {problems:#?}"
        );
    }
    if require(Tool::DcpVerify).is_some() {
        let out = run_tool(Tool::DcpVerify, &["-q", dcp.to_str().unwrap()]).unwrap();
        assert!(out.trim().is_empty(), "dcpverify:\n{out}");
    }
}

#[test]
fn makes_a_valid_dcp_from_media_and_reuses_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let Some(film) = film_with_clip(dir.path(), 2.0) else {
        return;
    };
    let project = dir.path().join("project");
    film.save(&project).unwrap();
    let s = signer();
    let opts = MakeOptions {
        project_dir: Some(project.clone()),
        signer: Some(&s),
        ..MakeOptions::default()
    };
    let made = make_dcp(&film, &opts).unwrap();
    // 2 s of 25 fps = 50 frames, played at 24 fps (4% slower) = 50 DCP frames.
    assert_eq!((made.frames, made.reels, made.cached), (50, 1, 0));
    let report = made.report.as_ref().unwrap();
    assert!(report.is_ok(), "{:#?}", report.findings);
    assert!(
        made.name
            .starts_with("PIPELINE-TEST_TST-1_F_EN-XX_US-NR_51_2K_KET_")
    );
    oracles(&made.dir);

    // A metadata-only change: every frame comes from the cache.
    let mut film2 = film.clone();
    film2.metadata.distributor = Some("Ketcom".into());
    let again = make_dcp(
        &film2,
        &MakeOptions {
            overwrite: true,
            ..opts
        },
    )
    .unwrap();
    assert_eq!(again.encoded, 0, "all frames cached");
    assert!(again.report.unwrap().is_ok());
}

#[test]
fn encrypted_4k_multi_reel_dcp() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_clip(dir.path(), 3.0) else {
        return;
    };
    film.dcp.encrypted = true;
    film.dcp.resolution = Resolution::FourK;
    film.dcp.container = Container::Scope;
    film.content[0].video.fit = kdcp_image::fit::FitMode::Fill;
    // 200 Mbit/s at 24 fps ≈ 1.04 MB/frame: 0.05 GB is a 48-frame reel. (dcpverify warns
    // about frames above about 230 Mbit/s, so 250 with hard content draws warnings.)
    film.dcp.bandwidth_mbps = 200;
    film.dcp.reels = ReelMode::ByLength { gigabytes: 0.05 };
    let project = dir.path().join("project");
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(project.clone()),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    assert_eq!((made.frames, made.reels), (75, 2));
    let report = made.report.as_ref().unwrap();
    assert!(report.is_ok(), "{:#?}", report.findings);
    let keys = kdcp_project::keys::KeyStore::load(&project).unwrap();
    assert_eq!(keys.keys.len(), 2, "picture and sound keys saved");
    oracles(&made.dir);
}

#[test]
fn features_require_end_credit_markers() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_clip(dir.path(), 1.0) else {
        return;
    };
    film.dcp.content_kind = ContentKind::Feature;
    let err = make_dcp(
        &film,
        &MakeOptions {
            output: Some(dir.path().join("out")),
            ..MakeOptions::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("FFEC"), "{err}");
    film.markers.ffec = Some(10);
    film.markers.ffmc = Some(12);
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            output: Some(dir.path().join("out")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    assert!(made.report.as_ref().unwrap().is_ok());
    oracles(&made.dir);
}
