//! Copying packets from a demuxer to a muxer (no re-encoding): the muxers' output must be read the
//! same by ffprobe, and decode to the same pictures and samples as the original.

use ketkino_core::{FileSource, Packet, StreamKind};
use ketkino_format::{ContainerKind, MuxOptions, StreamParams, create_muxer, open};
use ketkino_testkit::{Tool, corpus_dir, ffmpeg_rawaudio, ffmpeg_rawvideo, ffprobe_json, require_tool};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ketkino-remux-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

/// Copies every stream of `src` into a new `kind` file at `dst`.
fn remux(src: &Path, dst: &Path, kind: ContainerKind, opts: MuxOptions, only: Option<StreamKind>) {
    let mut demux = open(Arc::new(FileSource::open(src).unwrap())).unwrap();
    let infos = demux.info().streams.clone();
    // The offsets come from each stream's first packet, so read ahead and replay.
    let mut packets: Vec<Packet> = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        if only.is_none_or(|k| infos[p.stream].kind == k) {
            packets.push(p);
        }
    }
    let mut mux = create_muxer(dst, kind, opts).unwrap();
    let mut map = std::collections::HashMap::new();
    for info in infos.iter().filter(|i| only.is_none_or(|k| i.kind == k)) {
        let Some(first) = packets.iter().find(|p| p.stream == info.index) else { continue };
        let idx = mux.add_stream(&StreamParams::with_first_packet(info.clone(), first)).unwrap();
        map.insert(info.index, idx);
    }
    for mut p in packets {
        p.stream = map[&p.stream];
        mux.write_packet(&p).unwrap();
    }
    mux.finish().unwrap();
}

fn corpus(name: &str) -> Option<PathBuf> {
    let p = corpus_dir().join(name);
    p.exists().then_some(p).or_else(|| {
        eprintln!("SKIPPED: {name} not in the corpus");
        None
    })
}

fn stream_summary(j: &serde_json::Value) -> Vec<String> {
    j["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{} {}x{} {} {} {}",
                s["codec_name"].as_str().unwrap_or("?"),
                s["width"],
                s["height"],
                s["sample_rate"].as_str().unwrap_or("-"),
                s["channels"],
                s["nb_frames"].as_str().unwrap_or("-")
            )
        })
        .collect()
}

#[test]
fn mp4_with_b_frames_and_aac_remuxes_to_mov_mp4_and_mkv() {
    let (ff, probe) = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let _ = (ff, probe);
    let Some(src) = corpus("gen/vfr_phone.mp4") else { return };
    let original = ffprobe_json(&src).unwrap();
    for (name, kind) in [("a.mp4", ContainerKind::Mp4), ("a.mov", ContainerKind::Mov), ("a.mkv", ContainerKind::Matroska)] {
        let dst = scratch(name);
        remux(&src, &dst, kind, MuxOptions { faststart: kind == ContainerKind::Mp4, ..Default::default() }, None);
        let j = ffprobe_json(&dst).unwrap_or_else(|e| panic!("{name}: ffprobe: {e}"));
        let (a, b) = (stream_summary(&original), stream_summary(&j));
        // Frame counts aren't reported for Matroska.
        if kind != ContainerKind::Matroska {
            assert_eq!(a, b, "{name}");
        }
        let (va, vb) = (ffmpeg_rawvideo(&src, "yuv420p", None).unwrap(), ffmpeg_rawvideo(&dst, "yuv420p", None).unwrap());
        assert_eq!(va.len(), vb.len(), "{name}: frame count");
        assert!(va == vb, "{name}: pictures differ from the original");
        let (aa, ab) = (ffmpeg_rawaudio(&src, "s16le").unwrap(), ffmpeg_rawaudio(&dst, "s16le").unwrap());
        assert!(aa.len().abs_diff(ab.len()) <= 4 * 2048, "{name}: audio length {} vs {}", ab.len(), aa.len());
        let d = (original["format"]["duration"].as_str().unwrap().parse::<f64>().unwrap() - j["format"]["duration"].as_str().unwrap().parse::<f64>().unwrap())
            .abs();
        assert!(d < 0.06, "{name}: duration differs by {d}");
        std::fs::remove_file(&dst).unwrap();
    }
}

#[test]
fn prores_remuxes_bit_exactly() {
    let (_, _) = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("fuzz/prores.mov") else { return };
    for (name, kind) in [("p.mov", ContainerKind::Mov), ("p.mkv", ContainerKind::Matroska)] {
        let dst = scratch(name);
        remux(&src, &dst, kind, MuxOptions::default(), None);
        assert_eq!(ffmpeg_rawvideo(&src, "yuv422p10le", None).unwrap(), ffmpeg_rawvideo(&dst, "yuv422p10le", None).unwrap(), "{name}");
        std::fs::remove_file(&dst).unwrap();
    }
}

#[test]
fn pcm_goes_to_wav_mov_and_mkv_unchanged() {
    let (_, _) = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/pcm24_51.wav") else { return };
    let want = ffmpeg_rawaudio(&src, "s24le").unwrap();
    for (name, kind) in [("w.wav", ContainerKind::Wav), ("w.mov", ContainerKind::Mov), ("w.mkv", ContainerKind::Matroska)] {
        let dst = scratch(name);
        remux(&src, &dst, kind, MuxOptions::default(), None);
        let j = ffprobe_json(&dst).unwrap();
        let s = &j["streams"][0];
        assert_eq!((s["channels"].as_i64(), s["sample_rate"].as_str()), (Some(6), Some("48000")), "{name}");
        assert!(ffmpeg_rawaudio(&dst, "s24le").unwrap() == want, "{name}: samples differ");
        std::fs::remove_file(&dst).unwrap();
    }
}

#[test]
fn matroska_and_mp4_survive_our_own_demuxer() {
    let Some(src) = corpus("gen/vfr_phone.mp4") else { return };
    for (name, kind) in [("o.mp4", ContainerKind::Mp4), ("o.mkv", ContainerKind::Matroska)] {
        let dst = scratch(name);
        remux(&src, &dst, kind, MuxOptions::default(), None);
        let d = open(Arc::new(FileSource::open(&dst).unwrap())).unwrap();
        let o = open(Arc::new(FileSource::open(&src).unwrap())).unwrap();
        assert_eq!(d.info().streams.len(), o.info().streams.len(), "{name}");
        assert_eq!(d.info().streams[0].video.as_ref().map(|v| (v.width, v.height)), o.info().streams[0].video.as_ref().map(|v| (v.width, v.height)));
        std::fs::remove_file(&dst).unwrap();
    }
}
