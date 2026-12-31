//! UI smoke tests: the real shell, driven through egui_kittest (accessibility tree).

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use kdcp::shell::Shell;
use kdcp_ui::ModeId;

fn harness(config: &std::path::Path) -> Harness<'static, Shell> {
    let config = config.to_path_buf();
    Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .build_eframe(move |cc| {
            let mut shell = Shell::new(&cc.egui_ctx, Some(ModeId::Editor), config);
            shell.set_notifications(false);
            shell
        })
}

#[test]
fn switches_modes_with_tabs_and_shortcuts() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    h.run();
    h.get_by_label("Player").click();
    h.run();
    assert_eq!(h.state().active_mode(), ModeId::Player);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num3);
    h.run();
    assert_eq!(h.state().active_mode(), ModeId::Batch);
}

/// A saved project with one examined 2 s HD clip.
fn project_with_clip(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    use kdcp_testkit::{ClipSpec, Tool, generate_clip, require};
    require(Tool::Ffmpeg)?;
    let clip = generate_clip(dir, "clip.mov", &ClipSpec::default()).unwrap();
    let mut film = kdcp_project::Film::new("UI Test");
    film.dcp.content_kind = kdcp_dcp::cpl::ContentKind::Test;
    let mut c = kdcp_project::Content::new(clip);
    kdcp_pipeline::examine::examine_content(&mut c, film.audio.channels).unwrap();
    film.content.push(c);
    let project = dir.join("UI Test");
    film.save(&project).unwrap();
    Some(project)
}

/// Lets background work (examine, preview frames) land.
fn settle(h: &mut Harness<'static, Shell>) {
    for _ in 0..60 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    h.run_ok();
}

#[test]
fn editor_opens_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let Some(project) = project_with_clip(dir.path()) else {
        return;
    };
    let mut h = harness(&dir.path().join("config"));
    h.state_mut().open_path(project);
    settle(&mut h);
    assert_eq!(h.state().active_mode(), ModeId::Editor);
    h.get_by_label("UI Test");
    h.get_by_label("Make DCP");

    // Plan Phase 4 smoke flow: change the container, then read the fit readouts.
    h.get_by_label("DCP").click();
    settle(&mut h);
    h.get_by_label("Video").click();
    settle(&mut h);
    // IMF output swaps the picture settings, and back.
    h.get_all_by_label("DCP")
        .last()
        .expect("the DCP tab")
        .click();
    settle(&mut h);
    h.get_by_label("IMF").click();
    settle(&mut h);
    h.get_by_label("Make IMF");
    h.get_by_label("Video").click();
    settle(&mut h);
    h.get_by_label("4:2:2 10-bit");
    h.get_by_label("Lossless");
    h.get_all_by_label("DCP")
        .last()
        .expect("the DCP tab")
        .click();
    settle(&mut h);
    h.get_all_by_label("DCP")
        .last()
        .expect("the output")
        .click();
    settle(&mut h);
    h.get_by_label("Make DCP");
    h.get_by_label("Video").click();
    settle(&mut h);
    h.get_by_label("Scope 2.39").click();
    settle(&mut h);
    h.get_by_label("Content").click();
    settle(&mut h);
    h.get_by_label("clip.mov   movie").click();
    settle(&mut h);
    h.get_by_label_contains("in 2048 × 858");
    // 16:9 fitted into Scope: full height, about three quarters of the width.
    h.get_by_label_contains("74.5% of the container width, 100.0% of its height");
    // Fill covers the whole Scope container and crops the source.
    h.get_by_label("Fill").click();
    settle(&mut h);
    h.get_by_label_contains("Fills 100.0% of the container width, 100.0% of its height");
    h.get_by_label("Undo").click();
    settle(&mut h);
    h.get_by_label_contains("74.5% of the container width, 100.0% of its height");
    h.get_by_label("Save").click();
    settle(&mut h);
    let saved = kdcp_project::Film::load(&dir.path().join("UI Test")).unwrap();
    assert_eq!(saved.dcp.container, kdcp_project::Container::Scope);
    assert_eq!(
        saved.content[0].video.fit,
        kdcp_image::fit::FitMode::Fit,
        "undo reverted Fill"
    );
}

#[test]
fn editor_lists_immersive_audio_files() {
    let dir = tempfile::tempdir().unwrap();
    let Some(project) = project_with_clip(dir.path()) else {
        return;
    };
    let mut film = kdcp_project::Film::load(&project).unwrap();
    film.immersive_audio = Some(kdcp_project::ImmersiveAudio {
        files: vec![dir.path().join("mix.mxf")],
    });
    film.audio.channels = 16;
    film.save(&project).unwrap();
    let mut h = harness(&dir.path().join("config"));
    h.state_mut().open_path(project.clone());
    settle(&mut h);
    h.get_by_label("DCP").click();
    settle(&mut h);
    h.get_by_label("Audio").click();
    settle(&mut h);
    h.get_by_label("mix.mxf");
    h.get_by_label("Add track file…");
    h.get_by_label("Remove").click();
    settle(&mut h);
    assert!(h.query_by_label("mix.mxf").is_none());
    h.get_by_label("Save").click();
    settle(&mut h);
    let saved = kdcp_project::Film::load(&project).unwrap();
    assert!(saved.immersive_audio.is_none());
}

/// Renders the window to `$KDCP_SCREENSHOT` (a .png path) for a visual check. With
/// `KDCP_SCREENSHOT_PROJECT=1` a project with a clip is open, or the project folder it names
/// (made with `kdcp new/add/set`); `KDCP_SCREENSHOT_DCP=<folder>` opens a DCP in the Player
/// instead; `KDCP_SCREENSHOT_MODE=player|batch|kdm` switches mode; `KDCP_SCREENSHOT_CLICK`
/// clicks labels in order (comma separated) first.
#[test]
#[ignore = "writes a screenshot; run with --ignored and KDCP_SCREENSHOT=out.png"]
fn screenshot() {
    let Some(out) = std::env::var_os("KDCP_SCREENSHOT") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir.path().join("config"));
    if let Some(named) = std::env::var_os("KDCP_SCREENSHOT_PROJECT") {
        let named = std::path::PathBuf::from(named);
        let project = if named.is_dir() {
            Some(named)
        } else {
            project_with_clip(dir.path())
        };
        if let Some(p) = project {
            h.state_mut().open_path(p);
            settle(&mut h);
        }
    }
    if let Some(dcp) = std::env::var_os("KDCP_SCREENSHOT_DCP") {
        h.state_mut().open_path(dcp.into());
        for _ in 0..4 {
            settle(&mut h);
        }
    }
    if let Ok(mode) = std::env::var("KDCP_SCREENSHOT_MODE") {
        let key = match mode.as_str() {
            "player" => egui::Key::Num2,
            "batch" => egui::Key::Num3,
            "kdm" => egui::Key::Num4,
            _ => egui::Key::Num1,
        };
        h.key_press_modifiers(egui::Modifiers::COMMAND, key);
        settle(&mut h);
    }
    if let Ok(clicks) = std::env::var("KDCP_SCREENSHOT_CLICK") {
        for label in clicks.split(',') {
            if let Some(n) = h.query_by_label(label) {
                n.click();
            }
            settle(&mut h);
        }
    }
    settle(&mut h);
    h.render().unwrap().save(out).unwrap();
}

#[test]
fn make_dcp_from_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let Some(project) = project_with_clip(dir.path()) else {
        return;
    };
    let mut h = harness(&dir.path().join("config"));
    h.state_mut().open_path(project.clone());
    settle(&mut h);
    h.get_by_label_contains("No hints");
    h.get_by_label("Make DCP").click();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while h.query_by_label_contains("DCP ready").is_none() {
        assert!(std::time::Instant::now() < deadline, "make did not finish");
        settle(&mut h);
    }
    let dcp = std::fs::read_dir(&project)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.is_dir()
                && p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("UI-TEST")
        })
        .expect("DCP folder");
    let report = kdcp_dcp::verify::verify(&dcp, &kdcp_dcp::verify::Options::default());
    assert!(report.is_ok(), "{:#?}", report.findings);
}

/// Makes a DCP from the project (through the pipeline) and returns its folder.
fn make_dcp_of(project: &std::path::Path, config: &std::path::Path) -> std::path::PathBuf {
    let film = kdcp_project::Film::load(project).unwrap();
    let signer = kdcp_pipeline::certs::load_or_create_signer(config).unwrap();
    kdcp_pipeline::make_dcp(
        &film,
        &kdcp_pipeline::MakeOptions {
            project_dir: Some(project.to_path_buf()),
            signer: Some(&signer),
            ..kdcp_pipeline::MakeOptions::default()
        },
    )
    .unwrap()
    .dir
}

#[test]
fn player_opens_and_plays_a_dcp() {
    let dir = tempfile::tempdir().unwrap();
    let Some(project) = project_with_clip(dir.path()) else {
        return;
    };
    let config = dir.path().join("config");
    let dcp = make_dcp_of(&project, &config);
    let mut h = harness(&config);
    h.state_mut().open_path(dcp);
    settle(&mut h);
    assert_eq!(h.state().active_mode(), ModeId::Player);
    assert!(h.query_all_by_label_contains("UI-TEST").count() >= 1);
    h.get_by_label("Verify DCP");
    h.get_by_label("Load KDM…");
    // Play for a moment: the clock advances and the stats line is shown.
    h.get_by_label("▶").click();
    for _ in 0..40 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    h.get_by_label_contains("dropped");
    h.get_by_label("⏸").click();
    settle(&mut h);
}

/// `KDCP_SCREENSHOT_PLAYER=1` opens a DCP made from the clip in the Player first.
#[test]
#[ignore = "writes a screenshot of the Player"]
fn screenshot_player() {
    let Some(out) = std::env::var_os("KDCP_SCREENSHOT") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let Some(project) = project_with_clip(dir.path()) else {
        return;
    };
    let config = dir.path().join("config");
    let dcp = make_dcp_of(&project, &config);
    let mut h = harness(&config);
    h.state_mut().open_path(dcp);
    settle(&mut h);
    h.render().unwrap().save(out).unwrap();
}

#[test]
fn player_plays_an_encrypted_dcp_after_loading_a_kdm() {
    use kdcp_core::{Timestamp, Uuid};
    use kdcp_kdm::{KdmKey, KdmRequest};
    let dir = tempfile::tempdir().unwrap();
    let Some(project) = project_with_clip(dir.path()) else {
        return;
    };
    let config = dir.path().join("config");
    let mut film = kdcp_project::Film::load(&project).unwrap();
    film.dcp.encrypted = true;
    film.save(&project).unwrap();
    let dcp = make_dcp_of(&project, &config);

    // A KDM from a maker's certificate to the player's own (the one in the config folder).
    let player = kdcp_pipeline::certs::load_or_create_decryption(&config).unwrap();
    let maker = kdcp_crypto::generate_chain(&kdcp_crypto::ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-3600),
    ))
    .unwrap();
    let cpl = kdcp_dcp::reader::Dcp::open(&dcp).unwrap().cpls[0]
        .cpl
        .clone();
    let store = kdcp_project::keys::KeyStore::load(&project).unwrap();
    let keys: Vec<KdmKey> = store
        .keys
        .iter()
        .map(|k| {
            let mut key = [0u8; 16];
            for (i, b) in key.iter_mut().enumerate() {
                *b = u8::from_str_radix(&k.key[2 * i..2 * i + 2], 16).unwrap();
            }
            KdmKey {
                key_type: k.kind.clone(),
                key_id: k.id,
                key,
            }
        })
        .collect();
    let kdm_xml = kdcp_kdm::build(
        &KdmRequest {
            cpl_id: cpl.id,
            content_title: &cpl.content_title,
            annotation: None,
            keys: &keys,
            recipient: player.chain.leaf(),
            not_valid_before: Timestamp::now().add_seconds(-3600),
            not_valid_after: Timestamp::now().add_seconds(86_400),
            issue_date: Timestamp::now(),
            content_authenticator: None,
            disable_forensic_picture: false,
            disable_forensic_audio: false,
            protect_data_channels: false,
            formulation: kdcp_kdm::Formulation::default(),
            trusted_devices: &[],
        },
        &maker,
    )
    .unwrap();
    let kdm_path = dir.path().join("kdm.xml");
    std::fs::write(&kdm_path, kdm_xml).unwrap();
    let _ = Uuid::nil();

    let mut h = harness(&config);
    h.state_mut().open_path(dcp);
    settle(&mut h);
    h.get_by_label_contains("key(s) needed");
    h.state_mut().open_path(kdm_path);
    settle(&mut h);
    h.get_by_label("🔓 Unlocked");
    h.get_by_label_contains("KDM accepted");
}

#[test]
fn editor_to_kdm_mode_makes_kdms_for_ticked_screens() {
    use kdcp_core::{Timestamp, Uuid};
    use kdcp_kdm::db::{Cinema, CinemaDb, Screen};
    let dir = tempfile::tempdir().unwrap();
    let Some(project) = project_with_clip(dir.path()) else {
        return;
    };
    let config = dir.path().join("config");
    let mut film = kdcp_project::Film::load(&project).unwrap();
    film.dcp.encrypted = true;
    film.save(&project).unwrap();
    let dcp = make_dcp_of(&project, &config);
    let cpl = kdcp_dcp::reader::Dcp::open(&dcp).unwrap().cpls[0].cpl.id;

    // A cinema with two screens, each with its own certificate.
    let from = Timestamp::now().add_seconds(-3600);
    let screens: Vec<(Screen, kdcp_crypto::Signer)> = ["1", "2"]
        .iter()
        .map(|n| {
            let chain = kdcp_crypto::generate_chain(&kdcp_crypto::ChainSpec::kdcp_decryption(from))
                .unwrap();
            (
                Screen {
                    name: format!("Screen {n}"),
                    certificate_pem: chain.chain.leaf().to_pem(),
                    ..Screen::default()
                },
                chain,
            )
        })
        .collect();
    let db = CinemaDb {
        cinemas: vec![Cinema {
            name: "Rex".into(),
            utc_offset_minutes: 60,
            screens: screens.iter().map(|s| s.0.clone()).collect(),
            ..Cinema::default()
        }],
    };
    db.save(&config).unwrap();

    let mut h = harness(&config);
    h.state_mut().open_path(project.clone());
    settle(&mut h);
    // The Editor's "Make KDMs…" opens KDM mode on this film's encrypted composition.
    h.get_by_label("Make KDMs…").click();
    settle(&mut h);
    assert_eq!(h.state().active_mode(), ModeId::Kdm);
    h.get_by_label_contains("2 key(s)");
    h.get_by_label("Select all screens of Rex").click();
    settle(&mut h);
    h.get_by_label("Create 2 KDM(s)").click();
    settle(&mut h);
    h.get_by_label_contains("Wrote 2 KDM(s)");

    let out = project.join("KDMs");
    let mut files: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), 2, "{files:?}");
    let store = kdcp_project::keys::KeyStore::load(&project).unwrap();
    for (file, (_, chain)) in files.iter().zip(&screens) {
        let kdm = kdcp_kdm::Kdm::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(kdm.cpl_id, cpl);
        let keys = kdm.decrypt(&chain.key).unwrap();
        assert_eq!(keys.len(), store.keys.len());
        kdm.validate(chain.chain.leaf(), Some(cpl), Timestamp::now())
            .unwrap();
        let _ = Uuid::nil();
    }
}

/// A KDM mode screenshot with a small database (for visual checks).
#[test]
#[ignore = "writes a screenshot of KDM mode"]
fn screenshot_kdm() {
    use kdcp_kdm::db::{Cinema, CinemaDb, Screen};
    let Some(out) = std::env::var_os("KDCP_SCREENSHOT") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let from = kdcp_core::Timestamp::now().add_seconds(-3600);
    let mk = |n: &str| {
        let c =
            kdcp_crypto::generate_chain(&kdcp_crypto::ChainSpec::kdcp_decryption(from)).unwrap();
        Screen {
            name: n.into(),
            certificate_pem: c.chain.leaf().to_pem(),
            ..Screen::default()
        }
    };
    CinemaDb {
        cinemas: vec![
            Cinema {
                name: "Rex Cinema".into(),
                utc_offset_minutes: 120,
                screens: vec![mk("Screen 1"), mk("Screen 2")],
                ..Cinema::default()
            },
            Cinema {
                name: "Odeon".into(),
                screens: vec![mk("Main")],
                ..Cinema::default()
            },
        ],
    }
    .save(&config)
    .unwrap();
    let mut h = harness(&config);
    h.get_by_label("KDM").click();
    settle(&mut h);
    h.get_by_label("Select all screens of Rex Cinema").click();
    settle(&mut h);
    h.render().unwrap().save(out).unwrap();
}
