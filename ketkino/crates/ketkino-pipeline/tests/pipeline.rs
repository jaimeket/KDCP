//! The pipeline on sources made in the test: counts, timing, timecode, filters, cancel, resume.

mod common;

use common::*;
use ketkino_codec::HwPolicy;
use ketkino_core::{ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, Error, Rational, StreamKind, TransferFunction};
use ketkino_pipeline::*;

fn job_prores() -> TranscodeJob {
    TranscodeJob { video: Some(prores("standard")), audio: Some(pcm16()), hw: HwPolicy::Off, ..Default::default() }
}

fn tc_of(info: &ketkino_format::MediaInfo) -> Option<String> {
    info.streams.iter().find_map(|s| s.start_timecode.clone())
}

#[test]
fn counts_sync_and_timecode_survive() {
    let _g = guard();
    let src = scratch("a.mp4");
    make(&src, &Source { timecode: Some("01:00:00:00"), ..Default::default() }, true);
    let out = scratch("a.mov");
    let r = transcode(&src, &out, &job_prores()).unwrap();
    assert_eq!(r.video_frames, 50);
    assert_eq!(r.audio_samples, 96000);
    let i = info(&out);
    assert!((video_seconds(&i) - 2.0).abs() < 0.001, "{}", video_seconds(&i));
    assert!((audio_seconds(&i) - 2.0).abs() < 0.001, "{}", audio_seconds(&i));
    assert_eq!(tc_of(&i).as_deref(), Some("01:00:00:00"));
    assert_eq!(video_frames(&out).len(), 50);
    // Each picture is the one it was: the square moves 8 pixels a frame.
    let frames = video_frames(&out);
    for (n, f) in frames.iter().enumerate().take(10) {
        let x = square_x(f);
        assert!((x as i64 - ((n * 8) % 304) as i64).abs() <= 1, "frame {n}: square at {x}");
    }
}

#[test]
fn frame_rate_conversion_keeps_duration_and_retimes_the_timecode() {
    let _g = guard();
    let src = scratch("b.mp4");
    make(&src, &Source { timecode: Some("01:00:10:12"), ..Default::default() }, false);
    let out = scratch("b50.mov");
    let job = TranscodeJob { video: Some(prores("proxy")), frame_rate: Some(Rational::new(50, 1)), ..Default::default() };
    let r = transcode(&src, &out, &job).unwrap();
    assert_eq!(r.video_frames, 100);
    assert!((video_seconds(&info(&out)) - 2.0).abs() < 0.001);
    // Half a second into the second at 25 fps is frame 25 of 50.
    assert_eq!(tc_of(&info(&out)).as_deref(), Some("01:00:10:24"));
    let half = scratch("b12.mov");
    let job = TranscodeJob { video: Some(prores("proxy")), frame_rate: Some(Rational::new(25, 2)), ..Default::default() };
    assert_eq!(transcode(&src, &half, &job).unwrap().video_frames, 25);
}

#[test]
fn max_fps_divides_by_a_whole_number() {
    let _g = guard();
    let src = scratch("c.mp4");
    make(&src, &Source { frames: 60, fps: Rational::new(60, 1), audio_seconds: 1.0, ..Default::default() }, false);
    let out = scratch("c.mov");
    let job = TranscodeJob { video: Some(prores("proxy")), max_frame_rate: Some(30.0), ..Default::default() };
    assert_eq!(transcode(&src, &out, &job).unwrap().video_frames, 30);
}

#[test]
fn picture_filters_change_size_and_tags() {
    let _g = guard();
    let src = scratch("d.mp4");
    make(&src, &Source::default(), false);
    let base = TranscodeJob { video: Some(prores("proxy")), max_frames: Some(10), ..Default::default() };
    let size = |job: &TranscodeJob, name: &str| {
        let out = scratch(name);
        transcode(&src, &out, job).unwrap();
        let f = video_frames(&out);
        assert_eq!(f.len(), 10);
        (f[0].width, f[0].height)
    };
    let crop = TranscodeJob { video_filters: vec![VideoFilterSpec::Crop { x: 16, y: 10, width: 200, height: 100 }], ..base.clone() };
    assert_eq!(size(&crop, "d_crop.mov"), (200, 100));
    let pad = TranscodeJob { video_filters: vec![VideoFilterSpec::Pad { width: 400, height: 240, rgb: [0, 0, 0] }], ..base.clone() };
    assert_eq!(size(&pad, "d_pad.mov"), (400, 240));
    let letter = TranscodeJob { size: Some((320, 320)), fit: Fit::Letterbox, ..base.clone() };
    assert_eq!(size(&letter, "d_fit.mov"), (320, 320));
    // The 16:9 picture is in the middle with black above and below.
    let f = video_frames(&scratch("d_fit.mov"));
    assert!(luma_at(&f[0], 100, 2) <= 20, "bar");
    assert!(luma_at(&f[0], 5, 160) > 60, "picture");
    let fill = TranscodeJob { size: Some((180, 180)), fit: Fit::Fill, ..base.clone() };
    assert_eq!(size(&fill, "d_fill.mov"), (180, 180));
    let plain = TranscodeJob { size: Some((160, 90)), ..base };
    assert_eq!(size(&plain, "d_size.mov"), (160, 90));
}

#[test]
fn burn_in_draws_on_the_picture() {
    let _g = guard();
    let src = scratch("e.mp4");
    make(&src, &Source { frames: 10, audio_seconds: 0.4, ..Default::default() }, false);
    let plain = scratch("e_plain.mov");
    let burnt = scratch("e_burnt.mov");
    let base = TranscodeJob { video: Some(prores("hq")), ..Default::default() };
    transcode(&src, &plain, &base).unwrap();
    let job = TranscodeJob {
        video_filters: vec![VideoFilterSpec::Burnin { text: "TC {tc}".into(), position: PositionSpec::BottomLeft, size: 0.08, start_frame: 0 }],
        ..base
    };
    transcode(&src, &burnt, &job).unwrap();
    let (a, b) = (video_frames(&plain), video_frames(&burnt));
    let diff = |x: &ketkino_core::VideoFrame, y: &ketkino_core::VideoFrame, rows: std::ops::Range<usize>| -> usize {
        let (p, q) = (&x.cpu_planes().unwrap().0[0], &y.cpu_planes().unwrap().0[0]);
        rows.map(|r| (0..x.width as usize * 2).filter(|c| p.data[r * p.stride + c] != q.data[r * q.stride + c]).count()).sum()
    };
    assert!(diff(&a[3], &b[3], 150..180) > 100, "text in the bottom rows");
    assert_eq!(diff(&a[3], &b[3], 0..100), 0, "nothing above it");
    // The numbers change from frame to frame.
    assert!(diff(&b[0], &b[7], 150..180) > 50);
}

#[test]
fn hdr_to_sdr_changes_the_tags_and_the_picture() {
    let _g = guard();
    let pq = ColourInfo {
        primaries: ColourPrimaries::Bt2020,
        transfer: TransferFunction::Pq,
        matrix: ColourMatrix::Bt2020Ncl,
        range: ColourRange::Limited,
        mastering: None,
        max_cll: None,
    };
    let src = scratch("f.mp4");
    make(&src, &Source { frames: 6, audio_seconds: 0.2, colour: pq, ..Default::default() }, false);
    let kept = scratch("f_kept.mov");
    let tone = scratch("f_tone.mov");
    let base = TranscodeJob { video: Some(prores("hq")), ..Default::default() };
    transcode(&src, &kept, &base).unwrap();
    let job = TranscodeJob { video_filters: vec![VideoFilterSpec::Tonemap { curve: Default::default(), knee: None, peak_nits: None }], ..base };
    transcode(&src, &tone, &job).unwrap();
    let colour = |p: &std::path::Path| info(p).streams.iter().find(|s| s.kind == StreamKind::Video).unwrap().video.as_ref().unwrap().colour;
    assert_eq!(colour(&kept).transfer, TransferFunction::Pq);
    let c = colour(&tone);
    assert_eq!((c.transfer, c.primaries, c.matrix), (TransferFunction::Bt709, ColourPrimaries::Bt709, ColourMatrix::Bt709));
    // A PQ picture at code 90/255 is dark in light terms; the SDR picture's grey is much lower.
    let (a, b) = (&video_frames(&kept)[0], &video_frames(&tone)[0]);
    let mean = |f: &ketkino_core::VideoFrame| -> f64 {
        let p = &f.cpu_planes().unwrap().0[0];
        let v: Vec<f64> =
            (0..f.width as usize).map(|x| u16::from_le_bytes([p.data[100 * p.stride + 2 * x], p.data[100 * p.stride + 2 * x + 1]]) as f64).collect();
        v.iter().sum::<f64>() / v.len() as f64
    };
    assert!(mean(a) > mean(b) + 10.0, "{} vs {}", mean(a), mean(b));
}

#[test]
fn audio_filters() {
    let _g = guard();
    let src = scratch("g.mp4");
    make(&src, &Source { audio_seconds: 3.0, frames: 75, audio_amp: 0.02, ..Default::default() }, true);
    let out = scratch("g.mov");
    let job = TranscodeJob {
        video: Some(prores("proxy")),
        audio: Some(pcm16()),
        audio_filters: vec![AudioFilterSpec::Remix { channels: 1 }, AudioFilterSpec::Resample { rate: 44100 }],
        ..Default::default()
    };
    transcode(&src, &out, &job).unwrap();
    let (samples, rate, ch) = audio_samples(&out);
    assert_eq!((rate, ch), (44100, 1));
    assert!((samples.len() as i64 - 3 * 44100).abs() <= 2, "{}", samples.len());
    assert!((audio_seconds(&info(&out)) - 3.0).abs() < 0.01);

    // Loudness: the source is quiet; the output reads the target.
    let norm = scratch("g_norm.mov");
    let job = TranscodeJob { audio_filters: vec![AudioFilterSpec::Loudnorm { target_lufs: -23.0, true_peak_db: -1.0 }], ..job_prores() };
    transcode(&src, &norm, &job).unwrap();
    let (s, rate, ch) = audio_samples(&norm);
    let mut m = ketkino_filter::LoudnessMeter::new(rate, &ketkino_core::ChannelLayout::from_count(ch));
    let frame = ketkino_core::AudioFrame {
        format: ketkino_core::SampleFormat::F32,
        layout: ketkino_core::ChannelLayout::from_count(ch),
        sample_rate: rate,
        samples: s.len() / ch as usize,
        pts: None,
        data: s.iter().flat_map(|v| v.to_le_bytes()).collect(),
    };
    m.add(&frame).unwrap();
    let r = m.report();
    let l = r.integrated_lufs.unwrap();
    assert!((l - -23.0).abs() < 0.6, "{l} LUFS");
    assert!(r.true_peak_dbtp <= -0.9, "{} dBTP", r.true_peak_dbtp);
}

#[test]
fn a_late_audio_start_is_lined_up_with_the_picture() {
    let _g = guard();
    // Sound that starts after the picture gets silence in front: both streams end together.
    let src = scratch("h.mp4");
    make(&src, &Source { audio_seconds: 2.0, ..Default::default() }, true);
    let out = scratch("h.mov");
    transcode(&src, &out, &job_prores()).unwrap();
    let i = info(&out);
    assert!((audio_seconds(&i) - video_seconds(&i)).abs() < 0.02);
}

#[test]
fn progress_reports_speed_and_time_left_and_cancel_stops_the_job() {
    let _g = guard();
    let src = scratch("i.mp4");
    make(&src, &Source { frames: 250, width: 640, height: 360, audio_seconds: 10.0, ..Default::default() }, true);
    let out = scratch("i.mov");
    let ctl = Control::new();
    let c2 = ctl.clone();
    let watcher = std::thread::spawn(move || {
        let mut seen = None;
        loop {
            let p = c2.progress.snapshot();
            if p.frames >= 30 {
                seen = Some(p);
                c2.cancel.cancel();
                break;
            }
            if p.stage == "done" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        seen
    });
    let r = transcode_with(&src, &out, &job_prores(), &ctl);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    let p = watcher.join().unwrap().expect("progress went past 30 frames");
    assert_eq!(p.total_frames, Some(250));
    assert!(p.fps > 0.0 && p.fraction.unwrap() > 0.0 && p.fraction.unwrap() < 1.0 && p.eta_seconds.is_some(), "{p:?}");
    assert!(!out.exists(), "a cancelled job leaves no file");
}

#[test]
fn several_outputs_from_one_decode() {
    let _g = guard();
    let src = scratch("j.mp4");
    make(&src, &Source { frames: 40, width: 640, height: 360, audio_seconds: 1.6, timecode: Some("10:00:00:00"), ..Default::default() }, true);
    let (a, b) = (scratch("j_prores.mov"), scratch("j_h264.mp4"));
    let jobs = vec![
        (a.clone(), job_prores()),
        (
            b.clone(),
            TranscodeJob {
                video: Some(h264(23.0)),
                audio: Some((ketkino_core::CodecId::Aac, Default::default())),
                size: Some((320, 180)),
                max_frames: Some(30),
                ..Default::default()
            },
        ),
    ];
    let r = transcode_multi(&src, &jobs, &Control::new()).unwrap();
    assert_eq!((r[0].video_frames, r[1].video_frames), (40, 30));
    assert_eq!(video_frames(&a).len(), 40);
    let f = video_frames(&b);
    assert_eq!((f.len(), f[0].width), (30, 320));
    assert_eq!(tc_of(&info(&a)).as_deref(), Some("10:00:00:00"));
    assert_eq!(tc_of(&info(&b)).as_deref(), Some("10:00:00:00"));
    // The second output stops with its pictures (1.2 s), the first has all the sound.
    assert!((audio_seconds(&info(&a)) - 1.6).abs() < 0.01);
    assert!((audio_seconds(&info(&b)) - 1.2).abs() < 0.03, "{}", audio_seconds(&info(&b)));
}

fn packets(path: &std::path::Path, kind: StreamKind) -> Vec<Vec<u8>> {
    let mut d = ketkino_format::open_path(path).unwrap();
    let idx = d.info().streams.iter().find(|s| s.kind == kind).unwrap().index;
    let mut out = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == idx {
            out.push(p.data);
        }
    }
    out
}

#[test]
fn a_cancelled_job_resumes_and_makes_the_same_file() {
    let _g = guard();
    let src = scratch("k.mp4");
    make(&src, &Source { frames: 100, width: 320, height: 180, audio_seconds: 4.0, timecode: Some("00:59:58:00"), ..Default::default() }, true);
    let whole = scratch("k_whole.mov");
    let whole_job = job_prores();
    transcode(&src, &whole, &whole_job).unwrap();

    let out = scratch("k_resumed.mov");
    let job = TranscodeJob { resume: Some(Resume { segment_seconds: 1.0 }), ..job_prores() };
    // First run: cancel after some segments are done.
    let ctl = Control::new();
    let c2 = ctl.clone();
    let w = std::thread::spawn(move || {
        while c2.progress.snapshot().frames < 55 {
            if c2.progress.snapshot().stage == "done" {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        c2.cancel.cancel();
    });
    let r = transcode_with(&src, &out, &job, &ctl);
    w.join().unwrap();
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert!(!out.exists());
    let parts = std::path::PathBuf::from(format!("{}.ketkino-parts", out.display()));
    let done = std::fs::read_dir(&parts).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().ends_with(".part")).count();
    assert!(done >= 2, "audio and at least one segment are kept ({done} parts)");

    // Second run: continues.
    let ctl2 = Control::new();
    let r = transcode_with(&src, &out, &job, &ctl2).unwrap();
    assert!(r.segments_reused >= 1, "{r:?}");
    assert_eq!(r.video_frames, 100);
    assert!(!parts.exists(), "the parts are removed when the job is done");

    // The same file as one pass: ProRes codes every picture on its own, so the packets are identical.
    assert_eq!(packets(&out, StreamKind::Video), packets(&whole, StreamKind::Video));
    assert_eq!(packets(&out, StreamKind::Audio).concat(), packets(&whole, StreamKind::Audio).concat());
    let (a, b) = (info(&out), info(&whole));
    assert_eq!(tc_of(&a), tc_of(&b));
    assert!((video_seconds(&a) - video_seconds(&b)).abs() < 1e-6, "{} vs {}", video_seconds(&a), video_seconds(&b));
    assert!((audio_seconds(&a) - audio_seconds(&b)).abs() < 1e-6);
}

#[test]
fn resumable_h264_segments_play_straight_through() {
    let _g = guard();
    let src = scratch("l.mp4");
    make(&src, &Source { frames: 75, audio_seconds: 3.0, ..Default::default() }, true);
    let out = scratch("l.mp4.out.mp4");
    let job = TranscodeJob {
        video: Some(h264(20.0)),
        audio: Some((ketkino_core::CodecId::Aac, Default::default())),
        resume: Some(Resume { segment_seconds: 1.0 }),
        ..Default::default()
    };
    let r = transcode(&src, &out, &job).unwrap();
    assert_eq!((r.video_frames, r.segments_encoded), (75, 3));
    let i = info(&out);
    assert!((video_seconds(&i) - 3.0).abs() < 0.001, "{}", video_seconds(&i));
    let f = video_frames(&out);
    assert_eq!(f.len(), 75);
    // Every picture is where it should be, across the joins at 25 and 50.
    for n in [0usize, 24, 25, 26, 49, 50, 51, 74] {
        let x = square_x(&f[n]);
        assert!((x as i64 - ((n * 8) % 304) as i64).abs() <= 2, "frame {n}: square at {x}");
    }
    // Segments are cut at key frames.
    let mut d = ketkino_format::open_path(&out).unwrap();
    let vs = d.info().streams.iter().find(|s| s.kind == StreamKind::Video).unwrap().index;
    let mut keys = Vec::new();
    let mut n = 0;
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == vs {
            if p.keyframe {
                keys.push(n);
            }
            n += 1;
        }
    }
    assert!(keys.contains(&25) && keys.contains(&50), "{keys:?}");
}

#[test]
fn resume_ignores_parts_of_another_job() {
    let _g = guard();
    let src = scratch("m.mp4");
    make(&src, &Source { frames: 50, audio_seconds: 2.0, ..Default::default() }, true);
    let out = scratch("m.mov");
    let job = TranscodeJob { resume: Some(Resume { segment_seconds: 1.0 }), ..job_prores() };
    let ctl = Control::new();
    let c2 = ctl.clone();
    let w = std::thread::spawn(move || {
        while c2.progress.snapshot().frames < 30 {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        c2.cancel.cancel();
    });
    let _ = transcode_with(&src, &out, &job, &ctl);
    w.join().unwrap();
    // A different quality: nothing may be reused.
    let other = TranscodeJob { video: Some(prores("hq")), resume: Some(Resume { segment_seconds: 1.0 }), audio: Some(pcm16()), ..Default::default() };
    let r = transcode(&src, &out, &other).unwrap();
    assert_eq!(r.segments_reused, 0);
    assert_eq!(r.video_frames, 50);
}
