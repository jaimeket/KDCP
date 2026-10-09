//! UI smoke tests: the real shell, driven through egui_kittest (accessibility tree).

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use kdcp::shell::Shell;
use kdcp_ui::ModeId;

fn harness(config: &std::path::Path) -> Harness<'static, Shell> {
    let config = config.to_path_buf();
    Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .build_eframe(move |cc| Shell::new(&cc.egui_ctx, Some(ModeId::Editor), config))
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

/// Renders the window to `$KDCP_SCREENSHOT` (a .png path) for a visual check. With
/// `KDCP_SCREENSHOT_PROJECT=1` a project with a clip is open; `KDCP_SCREENSHOT_CLICK` clicks
/// labels in order (comma separated) first.
#[test]
#[ignore = "writes a screenshot; run with --ignored and KDCP_SCREENSHOT=out.png"]
fn screenshot() {
    let Some(out) = std::env::var_os("KDCP_SCREENSHOT") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir.path().join("config"));
    if std::env::var_os("KDCP_SCREENSHOT_PROJECT").is_some()
        && let Some(p) = project_with_clip(dir.path())
    {
        h.state_mut().open_path(p);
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
