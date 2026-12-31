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
        let mut args = vec!["-q"];
        if dcp.join("ASSETMAP").is_file() {
            args.push("--ignore-bv21-smpte"); // Interop DCPs
        }
        args.push(dcp.to_str().unwrap());
        let out = run_tool(Tool::DcpVerify, &args).unwrap();
        // Without a KDM dcpverify can't read encrypted subtitles; it says so, which is fine.
        let real: Vec<&str> = out
            .lines()
            .filter(|l| !l.contains("could not be checked because it is encrypted"))
            .filter(|l| !l.trim().is_empty())
            .collect();
        assert!(real.is_empty(), "dcpverify:\n{out}");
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
fn edits_a_dcp_without_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_clip(dir.path(), 4.0) else {
        return;
    };
    film.dcp.encrypted = true;
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(dir.path().join("project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    let out = dir.path().join("edited");
    let edited = kdcp_pipeline::edit::edit_dcp(
        &made.dir,
        0,
        &out,
        &kdcp_pipeline::edit::EditOptions {
            title: Some("RENAMED_TST-1_F_EN-XX_US-NR_51_2K_KET_20261010_KET_SMPTE_OV".into()),
            content_kind: Some(kdcp_dcp::cpl::ContentKind::Trailer),
            ratings: Some(vec![kdcp_dcp::cpl::Rating {
                agency: "http://rcq.qc.ca/2003/rating".into(),
                label: "G".into(),
            }]),
            markers: vec![("FFEC".into(), 50), ("LFEC".into(), 90)],
            ..Default::default()
        },
        &kdcp_pipeline::edit::EditContext {
            signer: Some(&s),
            ..Default::default()
        },
    )
    .unwrap();
    let before = kdcp_dcp::reader::Dcp::open(&made.dir).unwrap();
    let after = kdcp_dcp::reader::Dcp::open(&edited.dir).unwrap();
    let (b, a) = (&before.cpls[0].cpl, &after.cpls[0].cpl);
    assert_ne!(a.id, b.id);
    assert!(a.content_title.starts_with("RENAMED_"));
    assert_eq!(a.annotation.as_deref(), Some(a.content_title.as_str()));
    assert_eq!(a.content_kind, kdcp_dcp::cpl::ContentKind::Trailer);
    assert_eq!(a.ratings.len(), 1);
    let labels: Vec<_> = a.reels[0]
        .markers
        .as_ref()
        .unwrap()
        .markers
        .iter()
        .map(|m| (m.label.as_str(), m.offset))
        .collect();
    assert!(labels.contains(&("FFEC", 50)) && labels.contains(&("LFEC", 90)));
    assert_eq!(labels.iter().filter(|l| l.0 == "LFOC").count(), 1);
    assert!(labels.iter().any(|l| l.0 == "FFOC"));
    // Same picture and keys, and the files are links, not copies.
    let (pb, pa) = (
        b.reels[0].picture.as_ref().unwrap(),
        a.reels[0].picture.as_ref().unwrap(),
    );
    assert_eq!(pb.asset.id, pa.asset.id);
    assert_eq!(pb.asset.key_id, pa.asset.key_id);
    assert_eq!(pb.asset.hash, pa.asset.hash);
    let report = kdcp_dcp::verify::verify(&edited.dir, &Default::default());
    assert!(report.is_ok(), "{:#?}", report.findings);
    oracles(&edited.dir);
}

#[test]
fn qc_measures_picture_and_sound() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_clip(dir.path(), 6.0) else {
        return;
    };
    film.dcp.reels = ReelMode::ByLength { gigabytes: 0.1 };
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(dir.path().join("project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    let package = kdcp_playback::open_dcp(&made.dir).unwrap();
    let comp = kdcp_playback::Composition::open(&package, 0).unwrap();
    let report = kdcp_playback::qc::analyse(&comp, &|_, _| {}, &|| false).unwrap();
    assert_eq!(report.picture.frames, made.frames);
    assert!(report.picture.mean_mbps > 1.0 && report.picture.max_mbps < 250.0);
    assert!(report.picture.over_limit.is_empty());
    let audio = report.audio.as_ref().expect("the clip has sound");
    assert_eq!(audio.bad_length_frames, 0, "A/V lengths match");
    assert_eq!(audio.reel_lufs.len(), made.reels);
    assert_eq!(audio.channels.len(), comp.channels as usize);

    // Player extras: levels for the meters, and subtitles loaded on top of the DCP.
    assert_eq!(comp.sound_levels(10).unwrap().len(), comp.channels as usize);
    assert!(comp.subtitles().entries.is_empty());
    let srt = dir.path().join("extra.srt");
    std::fs::write(&srt, SRT).unwrap();
    comp.add_external_subtitles(kdcp_subs::Subtitles::load(&srt).unwrap());
    let subs = comp.subtitles();
    assert_eq!(subs.entries.len(), 2);
    assert_eq!(subs.entries[0].start, 4.0);
    assert_eq!(comp.clear_external_subtitles(), 1);
    assert!(comp.subtitles().entries.is_empty());
    assert!(
        report
            .issues
            .iter()
            .all(|i| i.level != kdcp_playback::qc::Level::Error),
        "{:#?}",
        report.issues
    );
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
fn plain_4k_dcp() {
    // Unencrypted, so the verifiers see the codestreams (guard bits, tile-parts, POC), here
    // with visual weighting, which must not make them any less DCI.
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_clip(dir.path(), 1.0) else {
        return;
    };
    film.dcp.resolution = Resolution::FourK;
    film.dcp.bandwidth_mbps = 200;
    film.dcp.visual_weighting = kdcp_project::VisualWeighting::Cinema;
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
    let report = made.report.as_ref().unwrap();
    assert!(
        !report.findings.iter().any(|f| f.code == "j2k-guard-bits"),
        "{:#?}",
        report.findings
    );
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

/// Bv2.1-friendly subtitles: the first at 4 s, each ≥ 15 frames, ≤ 2 lines of ≤ 52 chars.
const SRT: &str = "1\n00:00:04,000 --> 00:00:05,500\nHello, <i>cinema</i>.\n\n2\n00:00:06,000 --> 00:00:07,500\nA second subtitle\non two lines\n";

fn film_with_subtitles(dir: &Path, burn_in: bool) -> Option<Film> {
    let mut film = film_with_clip(dir, 10.0)?;
    let srt = dir.join("subs.srt");
    std::fs::write(&srt, SRT).unwrap();
    let mut c = Content::new(srt);
    examine_content(&mut c, film.audio.channels).unwrap();
    c.text.language = Some("fr".into());
    c.text.burn_in = burn_in;
    film.content.push(c);
    Some(film)
}

#[test]
fn subtitle_track_in_every_reel() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_subtitles(dir.path(), false) else {
        return;
    };
    // 10 s of 25 fps = 250 frames. 0.15 GB at 150 Mbit/s is 192 frames (8 s), so the cut
    // falls after the last subtitle and the second reel has none (Bv2.1 still wants an
    // asset there).
    film.dcp.bandwidth_mbps = 150;
    film.dcp.reels = ReelMode::ByLength { gigabytes: 0.15 };
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(dir.path().join("project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(made.reels, 2);
    assert!(made.name.contains("_EN-FR_"), "{}", made.name);
    let report = made.report.as_ref().unwrap();
    assert!(report.is_ok(), "{:#?}", report.findings);
    let dcp = kdcp_dcp::reader::Dcp::open(&made.dir).unwrap();
    let cpl = &dcp.cpls[0].cpl;
    assert!(cpl.reels.iter().all(|r| r.subtitle.is_some()));
    assert_eq!(cpl.reels[0].subtitle_language.as_deref(), Some("fr"));
    // The first reel's track holds both subtitles; the XML Id matches the MXF resource id.
    let mxf = dcp.assets[&cpl.reels[0].subtitle.as_ref().unwrap().id].clone();
    let mut tf = kdcp_mxf::TrackFile::open(&mxf).unwrap();
    let xml = tf.timed_text_xml(None).unwrap();
    assert!(
        xml.contains("TimeIn=\"00:00:04:00\"")
            && xml.contains("<Font Italic=\"yes\">cinema</Font>"),
        "{xml}"
    );
    let kdcp_mxf::Descriptor::TimedText { resource_id, .. } = tf.descriptor().clone() else {
        panic!("not timed text")
    };
    assert!(xml.contains(&format!("<Id>urn:uuid:{resource_id}</Id>")));
    oracles(&made.dir);
}

#[test]
fn encrypted_subtitles() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_subtitles(dir.path(), false) else {
        return;
    };
    film.dcp.encrypted = true;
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
    assert!(made.report.as_ref().unwrap().is_ok(), "{:#?}", made.report);
    let keys = kdcp_project::keys::KeyStore::load(&project).unwrap();
    assert!(keys.of_kind("MDSK").is_some(), "subtitle key saved");
    oracles(&made.dir);
}

#[test]
fn burned_in_subtitles_change_the_picture_not_the_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let Some(film) = film_with_subtitles(dir.path(), true) else {
        return;
    };
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(dir.path().join("project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    assert!(
        made.name.contains("_EN-fr_"),
        "lower case = burned in: {}",
        made.name
    );
    let dcp = kdcp_dcp::reader::Dcp::open(&made.dir).unwrap();
    assert!(dcp.cpls[0].cpl.reels.iter().all(|r| r.subtitle.is_none()));
    assert!(made.report.as_ref().unwrap().is_ok());
    oracles(&made.dir);
}

#[test]
fn interop_subtitle_tracks_are_xml_plus_font() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_subtitles(dir.path(), false) else {
        return;
    };
    film.dcp.standard = kdcp_dcp::Standard::Interop;
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(dir.path().join("project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    let report = made.report.as_ref().unwrap();
    assert!(report.is_ok(), "{:#?}", report.findings);
    let dcp = kdcp_dcp::reader::Dcp::open(&made.dir).unwrap();
    let sub = dcp.cpls[0].cpl.reels[0].subtitle.as_ref().unwrap();
    let path = dcp.assets[&sub.id].clone();
    let xml = std::fs::read_to_string(&path).unwrap();
    assert!(
        xml.contains("<DCSubtitle") && xml.contains("TimeIn=\"00:00:04:000\""),
        "{xml}"
    );
    assert!(xml.contains("<Language>French</Language>"), "{xml}");
    let font = xml
        .split("URI=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(
        path.with_file_name(font).is_file(),
        "font file {font} next to the XML"
    );
    let assetmap = std::fs::read_to_string(made.dir.join("ASSETMAP")).unwrap();
    assert!(assetmap.contains("/font.ttf"));
    let pkl = std::fs::read_dir(&made.dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("pkl_"))
        .unwrap();
    let pkl = std::fs::read_to_string(pkl.path()).unwrap();
    assert!(pkl.contains("asdcpKind=Subtitle") && pkl.contains("application/ttf"));
    let comp = kdcp_playback::Composition::open(&dcp, 0).unwrap();
    let subs = comp.subtitles();
    assert_eq!(subs.entries.len(), 2, "the Player reads Interop subtitles");
    assert_eq!(subs.entries[0].start, 4.0);
    oracles(&made.dir);
}

#[test]
fn makes_interop_dcps_plain_and_encrypted() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut film) = film_with_clip(dir.path(), 1.0) else {
        return;
    };
    film.dcp.standard = kdcp_dcp::Standard::Interop;
    let project = dir.path().join("project");
    film.save(&project).unwrap();
    let s = signer();
    for encrypted in [false, true] {
        film.dcp.encrypted = encrypted;
        let made = make_dcp(
            &film,
            &MakeOptions {
                project_dir: Some(project.clone()),
                signer: Some(&s),
                overwrite: true,
                ..MakeOptions::default()
            },
        )
        .unwrap();
        assert!(made.name.contains("_IOP_"), "{}", made.name);
        let report = made.report.as_ref().unwrap();
        assert!(report.is_ok(), "{:#?}", report.findings);
        assert!(made.dir.join("ASSETMAP").is_file());
        oracles(&made.dir);
    }
}

/// A VF refers to the OV's picture and sound and writes only its own subtitle track.
#[test]
fn version_file_references_the_ov() {
    let dir = tempfile::tempdir().unwrap();
    let Some(ov_film) = film_with_clip(dir.path(), 4.0) else {
        return;
    };
    let s = signer();
    let ov = make_dcp(
        &ov_film,
        &MakeOptions {
            project_dir: Some(dir.path().join("ov-project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();

    // The VF film holds only the subtitles.
    let srt = dir.path().join("subs.srt");
    std::fs::write(
        &srt,
        SRT.replace("00:00:04", "00:00:01")
            .replace("00:00:05", "00:00:02")
            .replace("00:00:06", "00:00:02")
            .replace("00:00:07", "00:00:03"),
    )
    .unwrap();
    let mut vf_film = Film::new("Pipeline Test");
    vf_film.dcp.content_kind = ContentKind::Test;
    vf_film.isdcf.rating = Some("NR".into());
    let mut c = Content::new(srt);
    examine_content(&mut c, vf_film.audio.channels).unwrap();
    c.text.language = Some("fr".into());
    vf_film.content.push(c);
    vf_film.reference = Some(kdcp_project::Reference {
        path: ov.dir.clone(),
        cpl: None,
    });
    let vf = make_dcp(
        &vf_film,
        &MakeOptions {
            project_dir: Some(dir.path().join("vf-project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    assert!(vf.name.contains("_VF"), "{}", vf.name);
    let files: Vec<String> = std::fs::read_dir(&vf.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !files
            .iter()
            .any(|f| f.starts_with("j2c_") || f.starts_with("pcm_")),
        "{files:?}"
    );
    assert!(files.iter().any(|f| f.starts_with("sub_")), "{files:?}");

    // Merged with the OV, the VF plays: picture decodes, subtitles come from the VF.
    let mut merged = kdcp_dcp::reader::Dcp::open(&ov.dir).unwrap();
    let vf_dcp = kdcp_dcp::reader::Dcp::open(&vf.dir).unwrap();
    merged.assets.extend(vf_dcp.assets.clone());
    merged.cpls.extend(vf_dcp.cpls.clone());
    let ov_cpl = &merged.cpls[0].cpl;
    let vf_index = merged
        .cpls
        .iter()
        .position(|c| c.cpl.id == vf.cpl_id)
        .unwrap();
    let vf_cpl = &merged.cpls[vf_index].cpl;
    assert_eq!(
        vf_cpl.reels[0].picture.as_ref().unwrap().asset.id,
        ov_cpl.reels[0].picture.as_ref().unwrap().asset.id
    );
    assert_eq!(
        vf_cpl.reels[0].sound.as_ref().unwrap().id,
        ov_cpl.reels[0].sound.as_ref().unwrap().id
    );
    assert!(vf_cpl.metadata.is_some(), "Bv2.1 metadata is kept");
    let comp = kdcp_playback::Composition::open(&merged, vf_index).unwrap();
    assert_eq!(comp.frames, ov.frames);
    assert!(!comp.picture_frame(0).unwrap().is_empty());
    assert!(!comp.subtitles().entries.is_empty());
    assert!(
        kdcp_dcp::verify::verify(&ov.dir, &Default::default()).is_ok(),
        "OV untouched"
    );
    // Verified with its OV the VF is clean; alone it can't find the OV's assets.
    let with_ov = kdcp_dcp::verify::verify_with_references(
        &vf.dir,
        std::slice::from_ref(&ov.dir),
        &Default::default(),
    );
    assert!(with_ov.is_ok(), "{:#?}", with_ov.findings);
    let alone = kdcp_dcp::verify::verify(&vf.dir, &Default::default());
    assert!(
        alone.errors().any(|f| f.code == "asset-not-in-assetmap"),
        "{:#?}",
        alone.findings
    );
}

/// An encrypted VF encrypts only its own new tracks; the OV's assets keep the OV's keys.
#[test]
fn encrypted_version_file() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut ov_film) = film_with_clip(dir.path(), 4.0) else {
        return;
    };
    ov_film.dcp.encrypted = true;
    let s = signer();
    let ov = make_dcp(
        &ov_film,
        &MakeOptions {
            project_dir: Some(dir.path().join("ov-project")),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    let srt = dir.path().join("subs.srt");
    std::fs::write(&srt, SRT.replace("00:00:04", "00:00:01")).unwrap();
    let mut vf_film = Film::new("Pipeline Test");
    vf_film.dcp.content_kind = ContentKind::Test;
    vf_film.dcp.encrypted = true;
    vf_film.isdcf.rating = Some("NR".into());
    let mut c = Content::new(srt);
    examine_content(&mut c, vf_film.audio.channels).unwrap();
    c.text.language = Some("fr".into());
    vf_film.content.push(c);
    vf_film.reference = Some(kdcp_project::Reference {
        path: ov.dir.clone(),
        cpl: None,
    });
    let project = dir.path().join("vf-project");
    let vf = make_dcp(
        &vf_film,
        &MakeOptions {
            project_dir: Some(project.clone()),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    let ov_dcp = kdcp_dcp::reader::Dcp::open(&ov.dir).unwrap();
    let vf_dcp = kdcp_dcp::reader::Dcp::open(&vf.dir).unwrap();
    let (ov_reel, vf_reel) = (&ov_dcp.cpls[0].cpl.reels[0], &vf_dcp.cpls[0].cpl.reels[0]);
    assert_eq!(
        vf_reel.picture.as_ref().unwrap().asset.key_id,
        ov_reel.picture.as_ref().unwrap().asset.key_id,
        "picture keeps the OV's key"
    );
    let sub_key = vf_reel.subtitle.as_ref().unwrap().key_id;
    assert!(sub_key.is_some(), "the VF's subtitles are encrypted");
    let keys = kdcp_project::keys::KeyStore::load(&project).unwrap();
    assert!(keys.of_kind("MDSK").is_some_and(|k| Some(k.id) == sub_key));
    // KDMs for the VF carry the VF's key only.
    let cpls = kdcp_pipeline::kdm::project_cpls(&project).unwrap();
    let source = kdcp_pipeline::kdm::project_source(&project, &cpls[0]).unwrap();
    assert_eq!(source.keys.len(), 1, "{}", source.origin);
    assert!(source.origin.contains("OV"), "{}", source.origin);
    let report = kdcp_dcp::verify::verify_with_references(
        &vf.dir,
        std::slice::from_ref(&ov.dir),
        &Default::default(),
    );
    assert!(report.is_ok(), "{:#?}", report.findings);
}

/// Mean absolute difference between the two eyes of frame 3 (12-bit code values).
fn eye_difference(dcp: &Path) -> f64 {
    use kdcp_j2k::J2kDecoder;
    let d = kdcp_dcp::reader::Dcp::open(dcp).unwrap();
    let pic = d.cpls[0].cpl.reels[0].picture.as_ref().unwrap();
    let mut tf = kdcp_mxf::TrackFile::open(&d.assets[&pic.asset.id]).unwrap();
    assert!(tf.is_stereo());
    let eye = |tf: &mut kdcp_mxf::TrackFile, right| {
        let cs = tf.read_eye(3, right, None).unwrap();
        kdcp_j2k::OpenJpeg.decode(&cs, 0).unwrap()
    };
    let (l, r) = (eye(&mut tf, false), eye(&mut tf, true));
    l.data()
        .iter()
        .zip(r.data())
        .map(|(a, b)| (*a as f64 - *b as f64).abs())
        .sum::<f64>()
        / l.data().len() as f64
}

fn clip_with(
    dir: &Path,
    name: &str,
    filter: Option<&str>,
    width: u32,
) -> Option<std::path::PathBuf> {
    require(Tool::Ffmpeg)?;
    Some(
        generate_clip(
            dir,
            name,
            &ClipSpec {
                seconds: 1.0,
                width,
                video_filter: filter.map(str::to_string),
                ..ClipSpec::default()
            },
        )
        .unwrap(),
    )
}

#[test]
fn makes_a_3d_dcp_from_left_and_right_files() {
    let dir = tempfile::tempdir().unwrap();
    let (Some(l), Some(r)) = (
        clip_with(dir.path(), "l.mov", None, 1920),
        clip_with(dir.path(), "r.mov", Some("negate"), 1920),
    ) else {
        return;
    };
    let mut film = Film::new("Three D");
    film.dcp.content_kind = ContentKind::Test;
    film.dcp.three_d = true;
    film.dcp.frame_rate = Some(kdcp_core::FrameRate::FPS_24);
    for (path, eye) in [(l, kdcp_project::Eye::Left), (r, kdcp_project::Eye::Right)] {
        let mut c = Content::new(path);
        examine_content(&mut c, film.audio.channels).unwrap();
        c.video.eye = eye;
        film.content.push(c);
    }
    let s = signer();
    for encrypted in [false, true] {
        film.dcp.encrypted = encrypted;
        let project = dir.path().join("project");
        film.save(&project).unwrap();
        let made = make_dcp(
            &film,
            &MakeOptions {
                project_dir: Some(project),
                signer: Some(&s),
                overwrite: true,
                ..MakeOptions::default()
            },
        )
        .unwrap();
        assert!(made.name.contains("-3D"), "{}", made.name);
        assert_eq!(made.frames, 25);
        let report = made.report.as_ref().unwrap();
        assert!(report.is_ok(), "{:#?}", report.findings);
        let files: Vec<_> = std::fs::read_dir(&made.dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("j2c_")
            })
            .collect();
        assert_eq!(files.len(), 1, "per-eye files are removed");
        let cpl = std::fs::read_to_string(
            std::fs::read_dir(&made.dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("cpl_"))
                .unwrap(),
        )
        .unwrap();
        assert!(
            cpl.contains("MainStereoscopicPicture") && cpl.contains("<FrameRate>48 1</FrameRate>")
        );
        if !encrypted {
            // The eyes differ (the right is a negative).
            let diff = eye_difference(&made.dir);
            assert!(diff > 300.0, "eyes differ by {diff}");
            oracles(&made.dir);
            // The Player shows the left eye at the DCP rate.
            let dcp = kdcp_dcp::reader::Dcp::open(&made.dir).unwrap();
            let comp = kdcp_playback::Composition::open(&dcp, 0).unwrap();
            assert_eq!((comp.fps, comp.frames), (24, 25));
            assert!(!comp.picture_frame(24).unwrap().is_empty());
        }
    }
}

#[test]
fn side_by_side_content_is_split_into_eyes() {
    let dir = tempfile::tempdir().unwrap();
    let Some(sbs) = clip_with(
        dir.path(),
        "sbs.mov",
        Some("split[a][b];[a]negate[c];[b][c]hstack"),
        960,
    ) else {
        return;
    };
    let mut film = Film::new("Three D");
    film.dcp.content_kind = ContentKind::Test;
    film.dcp.three_d = true;
    film.dcp.frame_rate = Some(kdcp_core::FrameRate::FPS_24);
    let mut c = Content::new(sbs);
    examine_content(&mut c, film.audio.channels).unwrap();
    c.video.eye = kdcp_project::Eye::SideBySide;
    film.content.push(c);
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(dir.path().join("project")),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    assert!(made.report.as_ref().unwrap().is_ok());
    let diff = eye_difference(&made.dir);
    assert!(diff > 300.0, "eyes differ by {diff}");
}
