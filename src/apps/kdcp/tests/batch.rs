//! Phase 7: the queue (engine jobs, Batch mode, `kdcp batch run`).

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use kdcp::shell::Shell;
use kdcp_engine::{EngineClient, JobSpec, JobState, LocalEngine, PipelineRunner};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, require};
use kdcp_ui::ModeId;

fn clip(dir: &Path, name: &str) -> std::path::PathBuf {
    generate_clip(
        dir,
        name,
        &ClipSpec {
            seconds: 1.0,
            width: 640,
            height: 360,
            ..ClipSpec::default()
        },
    )
    .unwrap()
}

fn wait_done(engine: &LocalEngine, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(300);
    while engine
        .jobs()
        .iter()
        .filter(|j| j.state.is_finished())
        .count()
        < n
    {
        assert!(
            Instant::now() < deadline,
            "jobs did not finish: {:#?}",
            engine.jobs()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn import_and_make_uses_the_template_and_makes_a_valid_dcp() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    // A template with Scope containers and a trailer content kind.
    let mut t = kdcp_project::Film::new("Ad template");
    t.dcp.container = kdcp_project::Container::Scope;
    t.dcp.content_kind = kdcp_dcp::cpl::ContentKind::Trailer;
    let template = kdcp_project::templates::save(&config, "Ads", &t).unwrap();
    let media = [
        clip(dir.path(), "spot one.mov"),
        clip(dir.path(), "spot two.mov"),
    ];
    let parent = dir.path().join("projects");

    let engine = LocalEngine::new(
        Arc::new(PipelineRunner {
            config_dir: config.clone(),
            threads: None,
            front_end: Default::default(),
        }),
        None,
        1,
    );
    for m in &media {
        engine.submit(JobSpec::ImportAndMake {
            media: m.clone(),
            template: Some(template.clone()),
            parent: parent.clone(),
            output_format: None,
        });
    }
    // The same template, as an IMF.
    engine.submit(JobSpec::ImportAndMake {
        media: media[0].clone(),
        template: Some(template.clone()),
        parent: dir.path().join("masters"),
        output_format: Some(kdcp_project::OutputFormat::Imf),
    });
    wait_done(&engine, 3);
    let (imf, dcps): (Vec<_>, Vec<_>) = engine.jobs().into_iter().partition(
        |j| matches!(&j.spec, JobSpec::ImportAndMake { output_format, .. } if output_format.is_some()),
    );
    let JobState::Done {
        output: Some(imf), ..
    } = &imf[0].state
    else {
        panic!("{:?}", imf[0].state)
    };
    let report = kdcp_pipeline::check_imf(imf, &[], true)
        .expect("an IMF")
        .unwrap();
    assert!(report.findings.is_empty(), "{:#?}", report.findings);
    for j in dcps {
        let JobState::Done {
            output: Some(dcp), ..
        } = &j.state
        else {
            panic!("{:?}", j.state)
        };
        let report = kdcp_dcp::verify::verify(dcp, &kdcp_dcp::verify::Options::default());
        assert!(report.is_ok(), "{:#?}", report.findings);
        // The DCP sits in its own project folder, named after the media.
        let project = dcp.parent().unwrap();
        let film = kdcp_project::Film::load(project).unwrap();
        assert_eq!(film.dcp.container, kdcp_project::Container::Scope);
        assert_eq!(film.content.len(), 1);
        assert!(
            dcp.file_name().unwrap().to_string_lossy().contains("_TLR-"),
            "{dcp:?}"
        );
    }
    let names: Vec<_> = std::fs::read_dir(&parent)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.contains(&"spot one".to_string()) && names.contains(&"spot two".to_string()),
        "{names:?}"
    );
}

#[test]
fn batch_mode_shows_and_reorders_the_queue() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let mut h = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .build_eframe({
            let config = config.clone();
            move |cc| {
                let mut s = Shell::new(&cc.egui_ctx, Some(ModeId::Batch), config);
                s.set_notifications(false);
                s
            }
        });
    let engine = h.state().engine();
    // Two jobs that fail fast (no such project) are enough to exercise the list.
    let a = engine.submit(JobSpec::MakeDcp {
        project: dir.path().join("nope-a"),
        output: None,
        overwrite: true,
    });
    let b = engine.submit(JobSpec::MakeDcp {
        project: dir.path().join("nope-b"),
        output: None,
        overwrite: true,
    });
    for _ in 0..80 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    h.get_by_label("Make DCP: nope-a");
    h.get_by_label("Make DCP: nope-b");
    assert!(
        engine
            .jobs()
            .iter()
            .all(|j| matches!(j.state, JobState::Failed { .. }))
    );
    // Move the second job up; the engine's order changes.
    assert_eq!(engine.jobs()[0].id, a);
    let ups: Vec<_> = h.query_all_by_label("▲").collect();
    ups[1].click(); // the first row's ▲ is disabled
    for _ in 0..10 {
        h.step();
    }
    assert_eq!(engine.jobs()[0].id, b);
    h.get_by_label("Clear finished").click();
    for _ in 0..10 {
        h.step();
    }
    assert!(engine.jobs().is_empty());
}

#[test]
fn cli_batch_run_makes_every_project_and_reports_failures() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_kdcp"))
            .args(args)
            .env("KDCP_CONFIG_DIR", &config)
            .output()
            .unwrap()
    };
    let root = dir.path().join("jobs");
    for n in ["a", "b"] {
        let p = root.join(n);
        assert!(
            run(&["new", p.to_str().unwrap(), "--name", n])
                .status
                .success()
        );
        let c = clip(dir.path(), &format!("{n}.mov"));
        assert!(
            run(&["add", p.to_str().unwrap(), c.to_str().unwrap()])
                .status
                .success()
        );
        assert!(
            run(&["set", p.to_str().unwrap(), "dcp.content_kind=short"])
                .status
                .success()
        );
    }
    let out = run(&["batch", "run", root.to_str().unwrap()]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(text.matches("ok ").count(), 2, "{text}");

    // A broken project fails the batch with a non-zero exit code.
    std::fs::write(root.join("a").join("project.kdcp"), "{ not json").unwrap();
    let out = run(&["batch", "run", root.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("FAILED"));
}
