//! Phase 12: edit projects in the app: the Editor's panel, the queue and the CLI.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use kdcp::shell::Shell;
use kdcp_core::Timestamp;
use kdcp_crypto::{ChainSpec, generate_chain};
use kdcp_dcp::reader::Dcp;
use kdcp_pipeline::edit::{EditJob, Encryption};
use kdcp_testkit::fixtures::{Fixture, build_fixture};
use kdcp_ui::ModeId;

/// A two-reel DCP (48 + 48 frames) in `dir/source`.
fn source(dir: &Path) -> PathBuf {
    let from = Timestamp::now().add_seconds(-86_400);
    let signer = generate_chain(&ChainSpec::kdcp_signer(from)).unwrap();
    let fixture = Fixture {
        reels: vec![48, 48],
        ..Fixture::default()
    };
    build_fixture(&dir.join("source"), &fixture, &signer)
        .unwrap()
        .dir
}

fn harness(config: &Path) -> Harness<'static, Shell> {
    let config = config.to_path_buf();
    Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .build_eframe(move |cc| {
            let mut shell = Shell::new(&cc.egui_ctx, Some(ModeId::Editor), config);
            shell.set_notifications(false);
            shell
        })
}

fn settle(h: &mut Harness<'static, Shell>) {
    for _ in 0..40 {
        h.step();
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn click(h: &mut Harness<'static, Shell>, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// Steps until a label containing `text` is on screen.
fn wait_for(h: &mut Harness<'static, Shell>, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while h.query_all_by_label_contains(text).next().is_none() {
        assert!(Instant::now() < deadline, "never saw {text:?}");
        settle(h);
    }
}

#[test]
fn the_editor_edits_a_dcp() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    let project = dir.path().join("My edit");
    EditJob {
        dcp: src,
        ..EditJob::default()
    }
    .save(&project)
    .unwrap();

    let mut h = harness(&dir.path().join("config"));
    h.state_mut().open_path(project.clone());
    settle(&mut h);
    assert_eq!(h.state().active_mode(), ModeId::Editor);
    wait_for(&mut h, "96 frames in 2 reel(s), from 96 frames in 2");

    // Join the reels, undo it, join again.
    click(&mut h, "Join reels 1 and 2");
    wait_for(&mut h, "96 frames in 1 reel(s)");
    click(&mut h, "Undo");
    wait_for(&mut h, "96 frames in 2 reel(s)");
    click(&mut h, "Join reels 1 and 2");

    // Move the playhead with the keyboard and trim there.
    for _ in 0..12 {
        h.key_press(egui::Key::ArrowRight);
        h.step();
    }
    settle(&mut h);
    click(&mut h, "Start here");
    wait_for(&mut h, "84 frames in 1 reel(s)");

    click(&mut h, "Encryption");
    click(&mut h, "Encrypt");
    click(&mut h, "Save");
    let saved = EditJob::load(&project).unwrap();
    assert_eq!(saved.options.join, [(1, 2)]);
    assert_eq!(saved.options.trim_start, 12);
    assert_eq!(saved.options.encryption, Encryption::Encrypt);

    click(&mut h, "Make DCP");
    wait_for(&mut h, "DCP ready");
    let out = saved.resolved(&project).unwrap().output;
    let cpl = Dcp::open(&out).unwrap().cpls[0].cpl.clone();
    assert_eq!((cpl.duration(), cpl.reels.len()), (84, 1));
    assert!(
        cpl.reels[0]
            .picture
            .as_ref()
            .unwrap()
            .asset
            .key_id
            .is_some()
    );
    let report = kdcp_dcp::verify::verify(&out, &kdcp_dcp::verify::Options::default());
    assert!(report.is_ok(), "{:#?}", report.findings);

    // The DKDM next to it opens in KDM mode.
    assert!(kdcp_pipeline::edit::dkdm_path(&out).is_file());
    click(&mut h, "Make KDMs…");
    assert_eq!(h.state().active_mode(), ModeId::Kdm);
}

#[test]
fn the_player_starts_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    let config = dir.path().join("config");
    let mut prefs = kdcp_ui::config::Preferences::load(&config);
    prefs.projects_folder = Some(dir.path().join("projects"));
    prefs.save(&config);

    let mut h = harness(&config);
    h.state_mut().open_path(src.clone());
    settle(&mut h);
    assert_eq!(h.state().active_mode(), ModeId::Player);
    click(&mut h, "Edit…");
    assert_eq!(h.state().active_mode(), ModeId::Editor);
    h.get_by_label("Edit a DCP");
    click(&mut h, "Create");
    wait_for(&mut h, "96 frames in 2 reel(s)");
    let made: Vec<_> = std::fs::read_dir(dir.path().join("projects"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(made.len(), 1);
    let job = EditJob::load(&made[0]).unwrap();
    assert_eq!(job.dcp, std::fs::canonicalize(src).unwrap());
}

#[test]
fn the_cli_saves_shows_and_runs_edit_projects() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_kdcp"))
            .args(args)
            .current_dir(dir.path())
            .env("KDCP_CONFIG_DIR", dir.path().join("config"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    };
    let src = src.to_str().unwrap();
    let save = [
        "edit",
        src,
        "--save-project",
        "jobs/one",
        "--trim-start",
        "1s",
        "--title",
        "CUT",
    ];
    let (ok, text) = run(&save);
    assert!(ok, "{text}");
    assert!(!run(&save).0, "a project is never overwritten");
    let (ok, text) = run(&["info", "jobs/one"]);
    assert!(
        ok && text.contains("72 frames in 2 reel(s), from 96"),
        "{text}"
    );

    // The queue runs it, twice: the second run replaces the first result.
    for _ in 0..2 {
        let (ok, text) = run(&["batch", "run", "jobs"]);
        assert!(ok && text.contains("Edit DCP: one"), "{text}");
    }
    let made = dir.path().join("jobs/one/CUT");
    assert_eq!(Dcp::open(&made).unwrap().cpls[0].cpl.duration(), 72);

    // `make` needs --force for that, as with film projects; -o goes elsewhere.
    assert!(!run(&["make", "jobs/one"]).0);
    let (ok, text) = run(&["make", "jobs/one", "--force"]);
    assert!(ok, "{text}");
    let (ok, text) = run(&["make", "jobs/one", "-o", "other"]);
    assert!(
        ok && dir.path().join("other/ASSETMAP.xml").is_file(),
        "{text}"
    );

    // An output outside the project is not replaced by the queue.
    let mut job = EditJob::load(&dir.path().join("jobs/one")).unwrap();
    job.output = dir.path().join("other");
    job.save(&dir.path().join("jobs/one")).unwrap();
    let (ok, text) = run(&["batch", "run", "jobs"]);
    assert!(!ok && text.contains("FAILED"), "{text}");
}
