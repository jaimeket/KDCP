//! The K5 acceptance run on a long 4K HEVC source: ProRes 422 HQ and H.264 1080p from one decode,
//! with bounded memory, A/V sync and timecode, then cancel and resume. It takes minutes, so it
//! is `#[ignore]`d: `cargo test --release -p ketkino-pipeline --test acceptance -- --ignored --nocapture`.
//! `KETKINO_ACCEPT_SECONDS` sets the length of the source (default 20).

mod common;

use common::*;
use ketkino_codec::HwPolicy;
use ketkino_core::{CodecId, Error, Rational};
use ketkino_pipeline::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Resident memory of this process in MB, sampled until `stop`; returns the samples.
fn sample_rss(stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Vec<u64>> {
    std::thread::spawn(move || {
        let pid = std::process::id().to_string();
        let mut v = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            if let Ok(o) = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid]).output()
                && let Some(kb) = String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok()
            {
                v.push(kb / 1024);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        v
    })
}

fn seconds() -> u32 {
    std::env::var("KETKINO_ACCEPT_SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(20)
}

fn long_source(name: &str) -> (std::path::PathBuf, u32) {
    let secs = seconds();
    let src = scratch(name);
    let t = std::time::Instant::now();
    make(
        &src,
        &Source {
            frames: secs * 24,
            width: 3840,
            height: 2160,
            fps: Rational::new(24, 1),
            audio_seconds: secs as f64,
            timecode: Some("01:00:00:00"),
            hevc: true,
            ..Default::default()
        },
        true,
    );
    eprintln!("source: {secs} s of 4K HEVC made in {:.1} s, {} MB", t.elapsed().as_secs_f64(), std::fs::metadata(&src).unwrap().len() >> 20);
    (src, secs * 24)
}

#[test]
#[ignore]
fn prores_and_h264_from_one_decode_with_bounded_memory() {
    let _g = guard();
    let (src, frames) = long_source("long.mp4");
    let (a, b) = (scratch("long_prores.mov"), scratch("long_h264.mp4"));
    let jobs = vec![
        (a.clone(), TranscodeJob { video: Some(prores("hq")), audio: Some(pcm16()), hw: HwPolicy::Auto, ..Default::default() }),
        (
            b.clone(),
            TranscodeJob {
                video: Some((
                    CodecId::H264,
                    ketkino_codec::EncoderSettings { hardware: true, rate: ketkino_codec::RateControl::Cbr { kbps: 8000 }, gop: 48, ..Default::default() },
                )),
                audio: Some((CodecId::Aac, Default::default())),
                size: Some((1920, 1080)),
                fit: Fit::Letterbox,
                ..Default::default()
            },
        ),
    ];
    let stop = Arc::new(AtomicBool::new(false));
    let sampler = sample_rss(stop.clone());
    let t = std::time::Instant::now();
    let r = transcode_multi(&src, &jobs, &Control::new()).unwrap();
    let secs = t.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    let rss = sampler.join().unwrap();
    let (first, second) = rss.split_at(rss.len() / 2);
    let (m1, m2) = (*first.iter().max().unwrap(), *second.iter().max().unwrap());
    eprintln!(
        "{frames} frames to ProRes 4K and H.264 1080p in {secs:.1} s ({:.1} fps); RSS peak {m1} MB (first half), {m2} MB (second half)",
        frames as f64 / secs
    );

    assert_eq!((r[0].video_frames, r[1].video_frames), (frames as u64, frames as u64));
    for o in [&a, &b] {
        let i = info(o);
        assert!((video_seconds(&i) - frames as f64 / 24.0).abs() < 0.01, "{o:?} video {}", video_seconds(&i));
        assert!((audio_seconds(&i) - frames as f64 / 24.0).abs() < 0.03, "{o:?} audio {}", audio_seconds(&i));
        assert_eq!(i.streams.iter().find_map(|s| s.start_timecode.clone()).as_deref(), Some("01:00:00:00"));
    }
    // Memory: a handful of 4K pictures and their queues, and no growth with the length.
    assert!(m2 <= m1 + m1 / 5 + 100, "memory grows: {m1} MB then {m2} MB");
    assert!(m2 < 3000, "{m2} MB");
}

#[test]
#[ignore]
fn a_long_encode_is_cancelled_and_resumed() {
    let _g = guard();
    let (src, frames) = long_source("long2.mp4");
    let out = scratch("long2.mov");
    let job = TranscodeJob { video: Some(prores("hq")), audio: Some(pcm16()), resume: Some(Resume { segment_seconds: 4.0 }), ..Default::default() };
    let ctl = Control::new();
    let c2 = ctl.clone();
    let seen = Arc::new(AtomicU64::new(0));
    let s2 = seen.clone();
    let w = std::thread::spawn(move || {
        loop {
            let p = c2.progress.snapshot();
            if p.frames >= (frames as u64) / 2 {
                s2.store(p.frames, Ordering::Relaxed);
                c2.cancel.cancel();
                return;
            }
            if p.stage == "done" {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    });
    let t = std::time::Instant::now();
    let r = transcode_with(&src, &out, &job, &ctl);
    w.join().unwrap();
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    let first = t.elapsed().as_secs_f64();
    let t = std::time::Instant::now();
    let r = transcode_with(&src, &out, &job, &Control::new()).unwrap();
    let second = t.elapsed().as_secs_f64();
    eprintln!(
        "cancelled at {} of {frames} frames after {first:.1} s; resumed: {} segments reused, {} encoded, in {second:.1} s",
        seen.load(Ordering::Relaxed),
        r.segments_reused,
        r.segments_encoded
    );
    assert!(r.segments_reused >= 1 && r.segments_encoded >= 1);
    assert_eq!(r.video_frames, frames as u64);
    let i = info(&out);
    assert!((video_seconds(&i) - frames as f64 / 24.0).abs() < 0.01);
    assert!((audio_seconds(&i) - frames as f64 / 24.0).abs() < 0.03);
    assert_eq!(i.streams.iter().find_map(|s| s.start_timecode.clone()).as_deref(), Some("01:00:00:00"));
}
