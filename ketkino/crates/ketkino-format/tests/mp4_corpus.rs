//! MP4/MOV demuxing on corpus files (skipped when the corpus isn't fetched).

use ketkino_core::{FileSource, Rational, StreamKind, Timestamp};
use ketkino_format::{Demuxer, SeekMode, open};
use ketkino_testkit::corpus_dir;
use std::sync::Arc;

fn demuxer(name: &str) -> Option<Box<dyn Demuxer>> {
    let path = corpus_dir().join(name);
    if !path.exists() {
        eprintln!("SKIPPED: {name} not in the corpus (cargo xtask fetch-corpus)");
        return None;
    }
    Some(open(Arc::new(FileSource::open(path).unwrap())).unwrap())
}

#[test]
fn reads_every_packet_in_order() {
    let Some(mut d) = demuxer("gen/vfr_phone.mp4") else { return };
    let expect: Vec<u64> = d.info().streams.iter().map(|s| s.packets.unwrap()).collect();
    let mut seen = vec![0u64; expect.len()];
    let mut last = vec![i64::MIN; expect.len()];
    let mut last_time = f64::MIN;
    while let Some(p) = d.read_packet().unwrap() {
        seen[p.stream] += 1;
        let dts = p.dts.unwrap();
        assert!(dts.value >= last[p.stream], "dts went backwards on stream {}", p.stream);
        last[p.stream] = dts.value;
        // Interleaved: global decode time never jumps back by more than one packet's duration.
        assert!(dts.seconds() >= last_time - 0.1);
        last_time = last_time.max(dts.seconds());
        assert!(!p.data.is_empty());
    }
    assert_eq!(seen, expect);
}

#[test]
fn seek_lands_on_the_last_keyframe_at_or_before_the_target() {
    // Short GOP so there is something to land on.
    let Some(mut d) = demuxer("gen/vfr_phone.mp4") else { return };
    let v = d.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
    let mut keys = Vec::new();
    while let Some(p) = d.read_packet().unwrap() {
        if p.stream == v && p.keyframe {
            keys.push(p.pts.unwrap().seconds());
        }
    }
    assert!(keys[0] <= 0.1, "the first video packet should be a keyframe");
    for target in [0.0, 0.9, 1.5, 2.0] {
        let reported = d.seek(v, Timestamp::new((target * 1000.0) as i64, Rational::new(1, 1000)), SeekMode::Exact).unwrap();
        assert!((reported.seconds() - target).abs() < 0.001);
        let mut first_video = None;
        while first_video.is_none() {
            let p = d.read_packet().unwrap().expect("packets after seek");
            if p.stream == v {
                first_video = Some(p);
            }
        }
        let p = first_video.unwrap();
        assert!(p.keyframe);
        let want = keys.iter().copied().filter(|&k| k <= target + 1e-6).fold(f64::MIN, f64::max);
        assert!((p.pts.unwrap().seconds() - want).abs() < 0.001, "target {target}: landed {}, want {want}", p.pts.unwrap().seconds());
    }
}

#[test]
fn truncated_files_end_cleanly() {
    for name in ["nasty/h264_truncated.mp4", "nasty/prores_truncated.mov"] {
        // A file cut inside mdat may lose its moov entirely; either a clean error or a short read.
        let path = corpus_dir().join(name);
        if !path.exists() {
            continue;
        }
        if let Ok(mut d) = open(Arc::new(FileSource::open(path).unwrap())) {
            let mut n = 0;
            while let Ok(Some(_)) = d.read_packet() {
                n += 1;
            }
            eprintln!("{name}: {n} packets before the end");
        }
    }
}
