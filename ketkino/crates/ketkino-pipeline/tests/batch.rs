//! The batch queue and watch folders.

mod common;

use common::*;
use ketkino_pipeline::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

fn small_job() -> TranscodeJob {
    TranscodeJob { video: Some(prores("proxy")), audio: Some(pcm16()), ..Default::default() }
}

fn source(name: &str, frames: u32) -> std::path::PathBuf {
    let p = scratch(name);
    make(&p, &Source { frames, audio_seconds: frames as f64 / 25.0, ..Default::default() }, true);
    p
}

#[test]
fn a_matrix_of_inputs_and_presets_runs_and_names_its_outputs() {
    let _g = guard();
    let (a, b) = (source("a.mp4", 10), source("b.mp4", 10));
    let out = scratch("out");
    std::fs::create_dir_all(&out).unwrap();
    let presets = vec![builtin_preset("prores-proxy").unwrap(), builtin_preset("h264-720p-web").unwrap()];
    let batch = Batch::new(BatchConfig::default());
    let ids = batch.add_matrix(&[a, b], &presets, &out).unwrap();
    assert_eq!(ids.len(), 4);
    batch.wait_idle();
    let mut names: Vec<String> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["a_h264-720p-web.mp4", "a_prores-proxy.mov", "b_h264-720p-web.mp4", "b_prores-proxy.mov"]);
    for id in ids {
        let i = batch.info(id).unwrap();
        assert!(matches!(i.state, JobState::Done(ref r) if r.video_frames == 10), "{:?}", i.state);
    }
    // 720p letterbox of a 320x180 source.
    assert_eq!(video_frames(&out.join("a_h264-720p-web.mp4"))[0].width, 1280);
}

#[test]
fn the_budget_limits_how_many_jobs_run_at_once() {
    let _g = guard();
    let src = source("s.mp4", 25);
    let running = Arc::new(Mutex::new((0usize, 0usize)));
    let batch = Batch::new(BatchConfig { max_jobs: 2, ..BatchConfig::default() });
    let r = running.clone();
    batch.on_event(move |e| {
        let mut g = r.lock().unwrap();
        match e {
            Event::Started(_) => {
                g.0 += 1;
                g.1 = g.1.max(g.0);
            }
            Event::Finished(..) => g.0 -= 1,
            Event::Queued(_) => {}
        }
    });
    // Sound-only jobs cost one core each, so only `max_jobs` limits them.
    for i in 0..6 {
        let id = batch.add(&src, &scratch(&format!("o{i}.wav")), TranscodeJob { audio: Some(pcm16()), ..Default::default() });
        assert_eq!(batch.info(id).unwrap().cost.cpu, 1);
    }
    batch.wait_idle();
    let peak = running.lock().unwrap().1;
    assert!((1..=2).contains(&peak), "{peak} jobs at once");
    assert!(batch.list().iter().all(|j| matches!(j.state, JobState::Done(_))));
}

#[test]
fn a_job_that_needs_the_whole_machine_runs_alone() {
    let _g = guard();
    let src = source("s.mp4", 25);
    let cfg = BatchConfig { max_jobs: 4, cpu: 4, ..BatchConfig::default() };
    let running = Arc::new(Mutex::new((0usize, 0usize)));
    let batch = Batch::new(cfg);
    let r = running.clone();
    batch.on_event(move |e| {
        let mut g = r.lock().unwrap();
        match e {
            Event::Started(_) => {
                g.0 += 1;
                g.1 = g.1.max(g.0);
            }
            Event::Finished(..) => g.0 -= 1,
            Event::Queued(_) => {}
        }
    });
    // A software encoder (DNxHR) takes every core: two of them can't overlap in a 4-core budget.
    let software = TranscodeJob {
        video: Some((ketkino_core::CodecId::Dnxhd, ketkino_codec::EncoderSettings { profile: Some("lb".into()), ..Default::default() })),
        ..small_job()
    };
    for i in 0..3 {
        let id = batch.add(&src, &scratch(&format!("p{i}.mov")), software.clone());
        assert_eq!(batch.info(id).unwrap().cost.cpu, 4);
    }
    batch.wait_idle();
    assert_eq!(running.lock().unwrap().1, 1);
}

#[test]
fn queued_jobs_can_be_cancelled_and_a_failure_does_not_stop_the_rest() {
    let _g = guard();
    let src = source("s.mp4", 25);
    let batch = Batch::new(BatchConfig { max_jobs: 1, ..BatchConfig::default() });
    batch.pause(true);
    let ok = batch.add(&src, &scratch("ok.mov"), small_job());
    let gone = batch.add(&src, &scratch("gone.mov"), small_job());
    // A codec the container can't hold: the job fails, politely.
    let bad = batch.add(&src, &scratch("bad.wav"), TranscodeJob { video: Some(prores("proxy")), ..Default::default() });
    let missing = batch.add(&scratch("nope.mp4"), &scratch("nope.mov"), small_job());
    batch.cancel(gone);
    batch.pause(false);
    batch.wait_idle();
    assert!(matches!(batch.info(ok).unwrap().state, JobState::Done(_)));
    assert!(matches!(batch.info(gone).unwrap().state, JobState::Cancelled));
    assert!(matches!(batch.info(bad).unwrap().state, JobState::Failed(_)), "{:?}", batch.info(bad).unwrap().state);
    assert!(matches!(batch.info(missing).unwrap().state, JobState::Failed(_)));
    assert!(!scratch("gone.mov").exists());
}

#[test]
fn a_running_job_can_be_cancelled_and_reports_progress() {
    let _g = guard();
    let src = scratch("long.mp4");
    make(&src, &Source { frames: 300, width: 640, height: 360, audio_seconds: 12.0, ..Default::default() }, true);
    let batch = Batch::new(BatchConfig::default());
    let id = batch.add(&src, &scratch("long.mov"), small_job());
    let mut seen = None;
    for _ in 0..2000 {
        if let Some(p) = batch.info(id).and_then(|i| i.progress).filter(|p| p.frames > 20) {
            seen = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let p = seen.expect("progress");
    assert!(p.fraction.unwrap() > 0.0 && p.fps > 0.0);
    batch.cancel(id);
    batch.wait_idle();
    assert!(matches!(batch.info(id).unwrap().state, JobState::Cancelled));
    assert!(!scratch("long.mov").exists());
}

#[test]
fn a_watch_folder_takes_files_once_they_stop_growing() {
    let _g = guard();
    let (inbox, out) = (scratch("inbox"), scratch("outbox"));
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let batch = Batch::new(BatchConfig::default());
    let mut w = WatchFolder::new(&inbox, &out, vec![builtin_preset("prores-proxy").unwrap()]).settle(Duration::from_secs(5));
    let t0 = SystemTime::now();
    assert!(w.poll_at(&batch, t0).unwrap().is_empty());
    // A copy in progress: it grows between looks, so it isn't taken.
    let file = inbox.join("clip.mp4");
    let src = source("full.mp4", 10);
    let bytes = std::fs::read(&src).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
    assert!(w.poll_at(&batch, t0 + Duration::from_secs(1)).unwrap().is_empty());
    std::fs::write(&file, &bytes).unwrap();
    assert!(w.poll_at(&batch, t0 + Duration::from_secs(2)).unwrap().is_empty());
    // Same size and time for 5 seconds: taken, and only once.
    assert!(w.poll_at(&batch, t0 + Duration::from_secs(4)).unwrap().is_empty());
    let ids = w.poll_at(&batch, t0 + Duration::from_secs(8)).unwrap();
    assert_eq!(ids.len(), 1);
    assert!(w.poll_at(&batch, t0 + Duration::from_secs(20)).unwrap().is_empty());
    // Other files in the folder are not media.
    std::fs::write(inbox.join("notes.txt"), "hello").unwrap();
    std::fs::write(inbox.join(".hidden.mp4"), &bytes).unwrap();
    assert!(w.poll_at(&batch, t0 + Duration::from_secs(30)).unwrap().is_empty());
    assert!(w.poll_at(&batch, t0 + Duration::from_secs(40)).unwrap().is_empty());
    batch.wait_idle();
    assert!(matches!(batch.info(ids[0]).unwrap().state, JobState::Done(_)));
    assert!(out.join("clip.mov").exists());
}

#[test]
fn a_watch_thread_picks_up_a_file_dropped_in_the_folder() {
    let _g = guard();
    let (inbox, out) = (scratch("inbox2"), scratch("outbox2"));
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let batch = Arc::new(Batch::new(BatchConfig::default()));
    let handle = WatchFolder::new(&inbox, &out, vec![builtin_preset("prores-proxy").unwrap()])
        .settle(Duration::from_millis(300))
        .spawn(batch.clone(), Duration::from_millis(100));
    let src = source("full.mp4", 10);
    std::fs::copy(&src, inbox.join("dropped.mp4")).unwrap();
    for _ in 0..200 {
        if batch.list().iter().any(|j| matches!(j.state, JobState::Done(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    handle.stop();
    assert!(batch.list().iter().any(|j| matches!(j.state, JobState::Done(_))), "{:?}", batch.list());
    assert!(out.join("dropped.mov").exists());
}
