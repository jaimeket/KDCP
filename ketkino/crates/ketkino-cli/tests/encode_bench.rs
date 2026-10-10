//! Encoder speed against the §6 targets. `cargo test -p ketkino-cli --test encode_bench --
//! --ignored --nocapture`; the frames are decoded and converted once (by ffmpeg, outside the timed
//! part), so the numbers are the encoders' alone: send every frame, drain, flush.

use ketkino_codec::{EncoderSettings, Frame, InputFormat, RateControl, StreamSpec, VideoSpec, open_encoder};
use ketkino_core::{CodecId, ColourInfo, PixelFormat, Rational, VideoFrame};
use ketkino_testkit::{Tool, corpus_dir, ffmpeg_rawvideo};
use std::time::Instant;

fn frames(file: &str, pix_fmt: &str, format: PixelFormat, w: u32, h: u32, n: u32) -> Option<Vec<VideoFrame>> {
    let path = corpus_dir().join(file);
    Tool::Ffmpeg.find()?;
    if !path.exists() {
        eprintln!("SKIPPED: {file} not in the corpus");
        return None;
    }
    let raw = ffmpeg_rawvideo(&path, pix_fmt, Some(n)).ok()?;
    let mut out = Vec::new();
    let mut pos = 0;
    let mut f = VideoFrame::alloc(w, h, format, ColourInfo::BT709_LIMITED);
    let size: usize = f.cpu_planes()?.0.iter().map(|p| p.data.len()).sum();
    while pos + size <= raw.len() {
        let mut fr = f.clone();
        let ketkino_core::FrameData::Cpu(pl) = &mut fr.data else { return None };
        for p in &mut pl.0 {
            let l = p.data.len();
            p.data.copy_from_slice(&raw[pos..pos + l]);
            pos += l;
        }
        out.push(fr);
    }
    f.pts = None;
    Some(out)
}

fn run(name: &str, codec: CodecId, settings: EncoderSettings, src: &[VideoFrame], colour: ColourInfo, target: f64) {
    let (w, h) = (src[0].width, src[0].height);
    let spec = VideoSpec { width: w, height: h, frame_rate: Rational::new(24, 1), sar: Rational::new(1, 1), colour };
    let mut enc = open_encoder(&codec, &StreamSpec::Video(spec), &settings).unwrap();
    assert_eq!(enc.input(), InputFormat::Video(src[0].format));
    let wrapped: Vec<Frame> = src.iter().cloned().map(Frame::Video).collect();
    let t = Instant::now();
    let (mut bytes, mut packets) = (0usize, 0usize);
    for f in &wrapped {
        enc.send(Some(f)).unwrap();
        while let Some(p) = enc.receive().unwrap() {
            bytes += p.data.len();
            packets += 1;
        }
    }
    enc.send(None).unwrap();
    while let Some(p) = enc.receive().unwrap() {
        bytes += p.data.len();
        packets += 1;
    }
    let secs = t.elapsed().as_secs_f64();
    assert_eq!(packets, src.len());
    let fps = src.len() as f64 / secs;
    eprintln!("BENCH {name}: {fps:.1} fps ({} Mbit/s) target >= {target}", (bytes as f64 * 8.0 / (src.len() as f64 / 24.0) / 1e6).round());
}

#[test]
#[ignore]
fn encoders_1080p() {
    let Some(src) = frames("gen/h264_1080p.mp4", "yuv420p", PixelFormat::Yuv420p8, 1920, 1080, 120) else { return };
    eprintln!("{} frames of 1080p", src.len());
    let c = ColourInfo::BT709_LIMITED;
    for preset in ["speed", "balanced", "quality"] {
        let s = EncoderSettings { rate: RateControl::Quality(20.0), preset: Some(preset.into()), ..Default::default() };
        run(&format!("h264 software {preset} crf20"), CodecId::H264, s, &src, c, 60.0);
    }
    let s = EncoderSettings { rate: RateControl::Vbr { target_kbps: 12_000, max_kbps: 20_000 }, hardware: true, ..Default::default() };
    run("h264 VideoToolbox 12M", CodecId::H264, s, &src, c, 200.0);
    let s = EncoderSettings { rate: RateControl::Vbr { target_kbps: 12_000, max_kbps: 20_000 }, hardware: true, bframes: 2, ..Default::default() };
    run("h264 VideoToolbox 12M bframes", CodecId::H264, s, &src, c, 200.0);
    let Some(src) = frames("gen/h264_1080p.mp4", "yuv422p10le", PixelFormat::Yuv422p10, 1920, 1080, 120) else { return };
    run("prores hq", CodecId::ProRes, EncoderSettings { profile: Some("hq".into()), ..Default::default() }, &src, c, 60.0);
    let Some(src) = frames("gen/h264_1080p.mp4", "yuv422p", PixelFormat::Yuv422p8, 1920, 1080, 120) else { return };
    run("dnxhr hq", CodecId::Dnxhd, EncoderSettings { profile: Some("hq".into()), ..Default::default() }, &src, c, 0.0);
}

#[test]
#[ignore]
fn hevc_4k_10_bit() {
    let Some(src) = frames("gen/hevc_2160p10_10s.mp4", "yuv420p10le", PixelFormat::Yuv420p10, 3840, 2160, 96) else { return };
    eprintln!("{} frames of 4K", src.len());
    let s = EncoderSettings { rate: RateControl::Vbr { target_kbps: 40_000, max_kbps: 60_000 }, gop: 48, profile: Some("main10".into()), ..Default::default() };
    run("hevc 4K 10-bit VideoToolbox 40M", CodecId::Hevc, s, &src, ColourInfo::BT709_LIMITED, 60.0);
}

/// Does a second hardware session add throughput? (One media engine on the M1.)
#[test]
#[ignore]
fn parallel_hardware_sessions() {
    let Some(src) = frames("gen/h264_1080p.mp4", "yuv420p", PixelFormat::Yuv420p8, 1920, 1080, 120) else { return };
    let wrapped: Vec<Frame> = src.iter().cloned().map(Frame::Video).collect();
    for sessions in [1usize, 2, 4] {
        let t = Instant::now();
        std::thread::scope(|sc| {
            for _ in 0..sessions {
                sc.spawn(|| {
                    let spec =
                        VideoSpec { width: 1920, height: 1080, frame_rate: Rational::new(24, 1), sar: Rational::new(1, 1), colour: ColourInfo::BT709_LIMITED };
                    let s = EncoderSettings { rate: RateControl::Vbr { target_kbps: 12_000, max_kbps: 20_000 }, hardware: true, ..Default::default() };
                    let mut enc = open_encoder(&CodecId::H264, &StreamSpec::Video(spec), &s).unwrap();
                    for f in &wrapped {
                        enc.send(Some(f)).unwrap();
                        while enc.receive().unwrap().is_some() {}
                    }
                    enc.send(None).unwrap();
                    while enc.receive().unwrap().is_some() {}
                });
            }
        });
        let fps = (sessions * src.len()) as f64 / t.elapsed().as_secs_f64();
        eprintln!("BENCH {sessions} parallel VideoToolbox sessions: {fps:.1} fps in total");
    }
}

#[test]
#[ignore]
fn prores_hq_1080p() {
    let c = ColourInfo::BT709_LIMITED;
    let Some(src) = frames(
        "gen/h264_1080p.mp4",
        "yuv422p10le",
        PixelFormat::Yuv422p10,
        1920,
        1080,
        std::env::var("KK_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(240),
    ) else {
        return;
    };
    let src: Vec<VideoFrame> = (0..std::env::var("KK_REPEAT").ok().and_then(|v| v.parse().ok()).unwrap_or(1)).flat_map(|_| src.clone()).collect();
    run("prores hq", CodecId::ProRes, EncoderSettings { profile: Some("hq".into()), ..Default::default() }, &src, c, 60.0);
}
