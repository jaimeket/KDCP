//! Our encoders and muxers against ffmpeg/ffprobe/MediaInfo as oracles: the files must be read the
//! way we wrote them, decode cleanly, and match the source within per-codec quality floors.

use ketkino_cli::transcode::{TranscodeJob, transcode};
use ketkino_codec::{EncoderSettings, HwPolicy, RateControl};
use ketkino_core::{CodecId, Rational};
use ketkino_testkit::{Tool, corpus_dir, ffmpeg_rawaudio, ffmpeg_rawvideo, ffprobe_json, psnr_u8, psnr_u16, require_tool, snr_f32le};
use std::path::{Path, PathBuf};

fn out(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ketkino-enc-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn corpus(name: &str) -> Option<PathBuf> {
    let p = corpus_dir().join(name);
    p.exists().then_some(p).or_else(|| {
        eprintln!("SKIPPED: {name} not in the corpus");
        None
    })
}

fn job(video: Option<(CodecId, EncoderSettings)>, audio: Option<(CodecId, EncoderSettings)>, frames: Option<u64>) -> TranscodeJob {
    TranscodeJob { video, audio, max_frames: frames, hw: HwPolicy::Off, ..Default::default() }
}

fn to16(b: &[u8]) -> Vec<u16> {
    b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()
}

/// MediaInfo's view of the first video track, as JSON, if mediainfo is installed.
fn mediainfo(path: &Path) -> Option<serde_json::Value> {
    let bin = Tool::Mediainfo.find()?;
    let o = std::process::Command::new(bin).arg("--Output=JSON").arg(path).output().ok()?;
    serde_json::from_slice(&o.stdout).ok()
}

#[test]
fn h264_in_mp4_decodes_and_matches_the_source() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/clean_h264_1080p.mp4") else { return };
    let dst = out("h264.mp4");
    let settings = EncoderSettings { rate: RateControl::Quality(18.0), bframes: 2, gop: 12, ..Default::default() };
    let r = transcode(&src, &dst, &job(Some((CodecId::H264, settings)), None, Some(24))).unwrap();
    assert_eq!(r.video_frames, 24);
    let j = ffprobe_json(&dst).unwrap();
    let s = &j["streams"][0];
    assert_eq!(
        (s["codec_name"].as_str(), s["width"].as_i64(), s["height"].as_i64(), s["nb_frames"].as_str()),
        (Some("h264"), Some(1920), Some(1080), Some("24"))
    );
    assert_eq!((s["color_space"].as_str(), s["color_range"].as_str(), s["pix_fmt"].as_str()), (Some("bt709"), Some("tv"), Some("yuv420p")));
    assert!(s["has_b_frames"].as_i64().unwrap_or(0) > 0, "B-frames were asked for");
    // Decodes without a single error and in the right order and number.
    let ours = ffmpeg_rawvideo(&dst, "yuv420p", None).unwrap();
    let theirs = ffmpeg_rawvideo(&src, "yuv420p", Some(24)).unwrap();
    assert_eq!(ours.len(), theirs.len());
    let db = psnr_u8(&ours, &theirs);
    eprintln!("h264 CRF 18 vs source: {db:.1} dB, {} bytes", r.bytes);
    assert!(db >= 38.0, "{db:.1} dB");
    if let Some(m) = mediainfo(&dst) {
        let v = m["media"]["track"].as_array().unwrap().iter().find(|t| t["@type"] == "Video").unwrap();
        assert_eq!(v["Format"], "AVC");
        assert_eq!(v["Width"], "1920");
        assert_eq!(v["colour_primaries"], "BT.709");
    }
    std::fs::remove_file(&dst).unwrap();
}

#[test]
fn prores_hq_in_mov_matches_the_source() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/clean_h264_1080p.mp4") else { return };
    let dst = out("prores.mov");
    let r = transcode(&src, &dst, &job(Some((CodecId::ProRes, EncoderSettings { profile: Some("hq".into()), ..Default::default() })), None, Some(12))).unwrap();
    assert_eq!(r.video_frames, 12);
    let j = ffprobe_json(&dst).unwrap();
    let s = &j["streams"][0];
    assert_eq!((s["codec_name"].as_str(), s["profile"].as_str(), s["pix_fmt"].as_str()), (Some("prores"), Some("HQ"), Some("yuv422p10le")));
    let ours = ffmpeg_rawvideo(&dst, "yuv422p10le", None).unwrap();
    let theirs = ffmpeg_rawvideo(&src, "yuv422p10le", Some(12)).unwrap();
    assert_eq!(ours.len(), theirs.len());
    let db = psnr_u16(&to16(&ours), &to16(&theirs), 1023);
    // Luma alone isolates the encoder from the 4:2:0 to 4:2:2 conversion (which differs from ffmpeg's).
    let luma = |b: &[u8]| -> Vec<u16> { b.chunks(1920 * 1080 * 4).flat_map(|f| to16(&f[..1920 * 1080 * 2])).collect() };
    let dl = psnr_u16(&luma(&ours), &luma(&theirs), 1023);
    eprintln!("prores hq vs source: {db:.1} dB all planes, {dl:.1} dB luma");
    assert!(dl >= 50.0 && db >= 40.0, "{db:.1} dB, luma {dl:.1} dB");
    std::fs::remove_file(&dst).unwrap();
}

#[test]
fn dnxhr_hq_in_mov_matches_the_source() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/clean_h264_1080p.mp4") else { return };
    let dst = out("dnx.mov");
    transcode(&src, &dst, &job(Some((CodecId::Dnxhd, EncoderSettings { profile: Some("hq".into()), ..Default::default() })), None, Some(6))).unwrap();
    let j = ffprobe_json(&dst).unwrap();
    assert_eq!(j["streams"][0]["codec_name"].as_str(), Some("dnxhd"));
    let ours = ffmpeg_rawvideo(&dst, "yuv422p", None).unwrap();
    let theirs = ffmpeg_rawvideo(&src, "yuv422p", Some(6)).unwrap();
    assert_eq!(ours.len(), theirs.len());
    let db = psnr_u8(&ours, &theirs);
    let luma = |b: &[u8]| -> Vec<u8> { b.chunks(1920 * 1080 * 2).flat_map(|f| f[..1920 * 1080].to_vec()).collect() };
    let dl = psnr_u8(&luma(&ours), &luma(&theirs));
    eprintln!("dnxhr hq vs source: {db:.1} dB all planes, {dl:.1} dB luma");
    assert!(dl >= 45.0 && db >= 38.0, "{db:.1} dB, luma {dl:.1} dB");
    std::fs::remove_file(&dst).unwrap();
}

/// A stereo chirp (no periodic content, so a misalignment shows up) as a 16-bit WAV.
fn chirp_wav() -> Option<PathBuf> {
    let ffmpeg = Tool::Ffmpeg.find()?;
    let p = out("chirp.wav");
    let ok = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "aevalsrc=0.5*sin(2*PI*(200+1500*t)*t)|0.5*sin(2*PI*(300+1000*t)*t):s=48000:d=3", "-c:a", "pcm_s16le"])
        .arg(&p)
        .status()
        .ok()?
        .success();
    ok.then_some(p)
}

#[test]
fn aac_in_mp4_is_aligned_and_exactly_as_long_as_the_source() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = chirp_wav() else { return };
    let dst = out("a.m4a");
    let r =
        transcode(&src, &dst, &job(None, Some((CodecId::Aac, EncoderSettings { rate: RateControl::Cbr { kbps: 192 }, ..Default::default() })), None)).unwrap();
    assert_eq!(r.audio_samples, 144_000);
    let j = ffprobe_json(&dst).unwrap();
    let s = &j["streams"][0];
    assert_eq!((s["codec_name"].as_str(), s["channels"].as_i64(), s["sample_rate"].as_str()), (Some("aac"), Some(2), Some("48000")));
    let (ours, theirs) = (ffmpeg_rawaudio(&dst, "f32le").unwrap(), ffmpeg_rawaudio(&src, "f32le").unwrap());
    // The edit list cuts both the priming and the padding: the same number of samples, in step.
    assert_eq!(ours.len(), theirs.len());
    let db = snr_f32le(&ours, &theirs);
    eprintln!("aac stereo 192 kbit/s vs source: {db:.1} dB SNR");
    assert!(db >= 35.0, "{db:.1} dB");
    let d: f64 = j["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((d - 3.0).abs() < 0.001, "duration {d}");
    std::fs::remove_file(&dst).unwrap();
}

#[test]
fn five_one_aac_keeps_every_channel_in_place() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/pcm24_51.wav") else { return };
    let dst = out("a51.m4a");
    transcode(&src, &dst, &job(None, Some((CodecId::Aac, EncoderSettings { rate: RateControl::Cbr { kbps: 384 }, ..Default::default() })), None)).unwrap();
    let ours = ffmpeg_rawaudio(&dst, "f32le").unwrap();
    assert_eq!(ours.len(), 144_000 * 6 * 4);
    // Every channel carries the tone except the LFE, which AAC low-passes to nothing.
    let rms = |ch: usize| -> f64 {
        let v: Vec<f64> = ours.as_chunks::<4>().0.iter().skip(ch).step_by(6).map(|b| f32::from_le_bytes(*b) as f64).collect();
        (v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64).sqrt()
    };
    for ch in [0, 1, 2, 4, 5] {
        assert!(rms(ch) > 0.05, "channel {ch} is silent ({})", rms(ch));
    }
    assert!(rms(3) < 0.02, "the LFE should be low-passed away, rms {}", rms(3));
    std::fs::remove_file(&dst).unwrap();
}

#[test]
fn pcm_in_wav_and_mov_is_bit_exact() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/pcm24_51.wav") else { return };
    let want = ffmpeg_rawaudio(&src, "s24le").unwrap();
    for name in ["p.wav", "p.mov", "p.mkv"] {
        let dst = out(name);
        let pcm24 = CodecId::Pcm { bits: 24, float: false, big_endian: false, signed: true };
        transcode(&src, &dst, &job(None, Some((pcm24, EncoderSettings::default())), None)).unwrap();
        assert!(ffmpeg_rawaudio(&dst, "s24le").unwrap() == want, "{name}");
        std::fs::remove_file(&dst).unwrap();
    }
}

#[test]
fn frame_rate_conversion_and_scaling() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/vfr_phone.mp4") else { return };
    let dst = out("cfr.mp4");
    let j = TranscodeJob {
        size: Some((640, 360)),
        frame_rate: Some(Rational::new(25, 1)),
        ..job(Some((CodecId::H264, EncoderSettings::default())), Some((CodecId::Aac, EncoderSettings::default())), None)
    };
    transcode(&src, &dst, &j).unwrap();
    let p = ffprobe_json(&dst).unwrap();
    let v = &p["streams"][0];
    assert_eq!((v["width"].as_i64(), v["height"].as_i64(), v["r_frame_rate"].as_str()), (Some(640), Some(360), Some("25/1")));
    // The source is 2.1 s of irregular frames: constant rate out is ~52 frames.
    let n: i64 = v["nb_frames"].as_str().unwrap().parse().unwrap();
    assert!((50..=55).contains(&n), "{n} frames");
    let a = &p["streams"][1];
    assert_eq!(a["codec_name"].as_str(), Some("aac"));
    std::fs::remove_file(&dst).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn hardware_h264_in_mp4_decodes_and_matches_the_source() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/clean_h264_1080p.mp4") else { return };
    let dst = out("hw_h264.mp4");
    let settings =
        EncoderSettings { rate: RateControl::Vbr { target_kbps: 12_000, max_kbps: 20_000 }, bframes: 2, gop: 12, hardware: true, ..Default::default() };
    let r = transcode(&src, &dst, &job(Some((CodecId::H264, settings)), None, Some(24))).unwrap();
    assert_eq!(r.video_frames, 24);
    let j = ffprobe_json(&dst).unwrap();
    let s = &j["streams"][0];
    assert_eq!((s["codec_name"].as_str(), s["nb_frames"].as_str(), s["pix_fmt"].as_str()), (Some("h264"), Some("24"), Some("yuv420p")));
    assert_eq!(s["color_space"].as_str(), Some("bt709"));
    let ours = ffmpeg_rawvideo(&dst, "yuv420p", None).unwrap();
    let theirs = ffmpeg_rawvideo(&src, "yuv420p", Some(24)).unwrap();
    assert_eq!(ours.len(), theirs.len());
    let db = psnr_u8(&ours, &theirs);
    eprintln!("hardware h264 12 Mbit/s vs source: {db:.1} dB, {} bytes", r.bytes);
    assert!(db >= 35.0, "{db:.1} dB");
    // the first frame is a keyframe at time 0, with the edit list hiding any reorder delay
    let first = ffprobe_json(&dst).unwrap();
    assert_eq!(first["streams"][0]["start_time"].as_str().map(|t| t.parse::<f64>().unwrap().abs() < 0.05), Some(true));
    std::fs::remove_file(&dst).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn hardware_hevc_10_bit_carries_hdr10_metadata() {
    use ketkino_core::{ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, MasteringDisplay, TransferFunction};
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/clean_h264_1080p.mp4") else { return };
    let dst = out("hw_hevc.mp4");
    let colour = ColourInfo {
        primaries: ColourPrimaries::Bt2020,
        transfer: TransferFunction::Pq,
        matrix: ColourMatrix::Bt2020Ncl,
        range: ColourRange::Limited,
        // P3-D65 mastering display, 1000 cd/m2 peak, 0.005 minimum
        mastering: Some(MasteringDisplay {
            primaries: [[13250, 34500], [7500, 3000], [34000, 16000]],
            white_point: [15635, 16450],
            max_luminance: 10_000_000,
            min_luminance: 50,
        }),
        max_cll: Some((1000, 400)),
    };
    let settings = EncoderSettings { rate: RateControl::Vbr { target_kbps: 20_000, max_kbps: 30_000 }, gop: 24, ..Default::default() };
    let mut j = job(Some((CodecId::Hevc, settings)), None, Some(24));
    j.colour = Some(colour);
    let r = transcode(&src, &dst, &j).unwrap();
    assert_eq!(r.video_frames, 24);
    let p = ffprobe_json(&dst).unwrap();
    let s = &p["streams"][0];
    assert_eq!((s["codec_name"].as_str(), s["profile"].as_str(), s["pix_fmt"].as_str()), (Some("hevc"), Some("Main 10"), Some("yuv420p10le")));
    assert_eq!((s["color_primaries"].as_str(), s["color_transfer"].as_str(), s["color_space"].as_str()), (Some("bt2020"), Some("smpte2084"), Some("bt2020nc")));
    assert_eq!(s["nb_frames"].as_str(), Some("24"));
    // the container's static metadata, as ffprobe reads the first frame
    let ffprobe = Tool::Ffprobe.find().unwrap();
    let o = std::process::Command::new(ffprobe).args(["-v", "error", "-read_intervals", "%+#1", "-show_frames", "-of", "json"]).arg(&dst).output().unwrap();
    let frames: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let side = frames["frames"][0]["side_data_list"].to_string();
    assert!(side.contains("Mastering display metadata"), "{side}");
    assert!(side.contains("Content light level metadata") && side.contains("1000") && side.contains("400"), "{side}");
    if let Some(m) = mediainfo(&dst) {
        let v = m["media"]["track"].as_array().unwrap().iter().find(|t| t["@type"] == "Video").unwrap();
        eprintln!("{}", serde_json::to_string_pretty(v).unwrap());
        assert_eq!(v["HDR_Format"].as_str().map(|f| f.contains("SMPTE ST 2086")), Some(true), "{v}");
        assert_eq!(v["MaxCLL"].as_str().map(|f| f.starts_with("1000")), Some(true));
    }
    let ours = ffmpeg_rawvideo(&dst, "yuv420p10le", None).unwrap();
    assert_eq!(ours.len(), 24 * 1920 * 1080 * 3);
    std::fs::remove_file(&dst).unwrap();
}

#[test]
fn prores_and_dnxhr_with_pcm_in_mxf_op1a() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/h264_aac.mkv") else { return };
    let pcm24 = CodecId::Pcm { bits: 24, float: false, big_endian: false, signed: true };
    for (codec, profile, name, pix) in [(CodecId::ProRes, "hq", "p.mxf", "yuv422p10le"), (CodecId::Dnxhd, "hq", "d.mxf", "yuv422p")] {
        let dst = out(name);
        let video = (codec.clone(), EncoderSettings { profile: Some(profile.into()), ..Default::default() });
        let r = transcode(&src, &dst, &job(Some(video), Some((pcm24.clone(), EncoderSettings::default())), Some(24))).unwrap();
        assert_eq!(r.video_frames, 24);
        let j = ffprobe_json(&dst).unwrap();
        assert_eq!(j["format"]["format_name"].as_str(), Some("mxf"));
        let streams = j["streams"].as_array().unwrap();
        let v = streams.iter().find(|s| s["codec_type"] == "video").unwrap();
        let a = streams.iter().find(|s| s["codec_type"] == "audio").unwrap();
        assert_eq!((v["codec_name"].as_str(), v["pix_fmt"].as_str(), v["width"].as_i64()), (Some(codec.name().as_str()), Some(pix), Some(1280)), "{name}");
        assert_eq!(a["codec_name"].as_str(), Some("pcm_s24le"));
        // decodes cleanly: every frame, and the audio as long as the 24 frames
        let ours = ffmpeg_rawvideo(&dst, pix, None).unwrap();
        let theirs = ffmpeg_rawvideo(&src, pix, Some(24)).unwrap();
        assert_eq!(ours.len(), theirs.len(), "{name}");
        let audio = ffmpeg_rawaudio(&dst, "s24le").unwrap();
        let channels = a["channels"].as_u64().unwrap() as usize;
        let seconds = audio.len() as f64 / (3 * channels * 48_000) as f64;
        assert!((seconds - 1.0).abs() < 0.01, "{name}: {seconds} s of audio");
        if let Some(m) = mediainfo(&dst) {
            let v = m["media"]["track"].as_array().unwrap().iter().find(|t| t["@type"] == "General").unwrap();
            assert_eq!(v["Format"], "MXF", "{name}");
            assert_eq!(v["Format_Profile"].as_str().map(|p| p.contains("OP-1a")), Some(true), "{name}: {v}");
        }
        std::fs::remove_file(&dst).unwrap();
    }
}

#[test]
fn image_sequences_png_tiff_dpx() {
    let _ = (require_tool!(Tool::Ffmpeg), require_tool!(Tool::Ffprobe));
    let Some(src) = corpus("gen/clean_h264_1080p.mp4") else { return };
    // swscale with exact rounding and per-pixel chroma upsampling is what our conversion mirrors
    let vf = "scale=flags=bilinear+accurate_rnd+full_chroma_int:in_color_matrix=bt709:in_range=tv:out_range=pc";
    let want = ketkino_testkit::ffmpeg_rawvideo_vf(&src, vf, "rgb24", Some(3)).unwrap();
    let dir = out("seq");
    for (codec, depth, name, codec_name, pix_fmt) in [
        (CodecId::Png, "8", "f_%04d.png", "png", "rgb24"),
        (CodecId::Tiff, "16", "f_%04d.tif", "tiff", "rgb48le"),
        (CodecId::Dpx, "10", "f_%04d.dpx", "dpx", "gbrp10le"),
    ] {
        let settings = EncoderSettings { profile: Some(depth.into()), ..Default::default() };
        let pattern = dir.join(name);
        let r = transcode(&src, &pattern, &job(Some((codec, settings)), None, Some(3))).unwrap();
        assert_eq!(r.video_frames, 3);
        let first = dir.join(name.replace("%04d", "0001"));
        let last = dir.join(name.replace("%04d", "0003"));
        assert!(last.exists() && !dir.join(name.replace("%04d", "0004")).exists(), "{name}");
        let j = ffprobe_json(&first).unwrap();
        assert_eq!((j["streams"][0]["codec_name"].as_str(), j["streams"][0]["pix_fmt"].as_str()), (Some(codec_name), Some(pix_fmt)), "{name}");
        // all three files back to 8-bit RGB: close to the source's RGB (our matrix maths against swscale's)
        let mut got = Vec::new();
        for n in 1..=3 {
            let f = dir.join(name.replace("%04d", &format!("{n:04}")));
            got.extend(ffmpeg_rawvideo(&f, "rgb24", None).unwrap());
        }
        assert_eq!(got.len(), want.len(), "{name}");
        let db = psnr_u8(&got, &want);
        eprintln!("{name}: {db:.1} dB against the source's RGB");
        assert!(db >= 40.0, "{name}: {db:.1} dB");
        // and our own reader reads the sequence back
        let back = ketkino_format::open_path(&first).unwrap();
        assert_eq!(back.info().streams.iter().filter(|s| s.video.is_some()).count(), 1);
        for n in 1..=3 {
            std::fs::remove_file(dir.join(name.replace("%04d", &format!("{n:04}")))).unwrap();
        }
    }
    std::fs::remove_dir(&dir).unwrap();
}
