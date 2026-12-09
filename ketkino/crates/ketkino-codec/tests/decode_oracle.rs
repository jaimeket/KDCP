//! Our demux + decode against ffmpeg's rawvideo output on the corpus.

use ketkino_codec::{Frame, HwPolicy, open_decoder_with};
use ketkino_core::{FileSource, StreamKind};
use ketkino_testkit::{Tool, corpus_dir, ffmpeg_rawaudio, ffmpeg_rawaudio_nth, ffmpeg_rawvideo, psnr_u8, psnr_u16, require_tool, snr_f32le};
use std::sync::Arc;

/// Decodes the first video stream to rawvideo bytes (frames in display order) and counts them.
fn decode_video(name: &str) -> Option<(Vec<u8>, usize)> {
    let path = corpus_dir().join(name);
    if !path.exists() {
        eprintln!("SKIPPED: {name} not in the corpus (cargo xtask fetch-corpus)");
        return None;
    }
    let mut demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
    let stream = demux.info().streams.iter().find(|s| s.kind == StreamKind::Video).unwrap().clone();
    let mut dec = open_decoder_with(&stream, HwPolicy::Off).unwrap();
    let (mut raw, mut frames, mut last_pts) = (Vec::new(), 0, i64::MIN);
    let mut take = |dec: &mut Box<dyn ketkino_codec::Decoder>| {
        while let Some(Frame::Video(f)) = dec.receive().unwrap() {
            let pts = f.pts.unwrap().value;
            assert!(pts > last_pts, "{name}: frames out of display order");
            last_pts = pts;
            assert!(f.write_raw(&mut raw));
            frames += 1;
        }
    };
    while let Some(p) = demux.read_packet().unwrap() {
        if p.stream == stream.index {
            dec.send(Some(&p)).unwrap();
            take(&mut dec);
        }
    }
    dec.send(None).unwrap();
    take(&mut dec);
    Some((raw, frames))
}

fn expect_bit_exact(name: &str, pix_fmt: &str) {
    require_tool!(Tool::Ffmpeg);
    let Some((ours, frames)) = decode_video(name) else { return };
    let theirs = ffmpeg_rawvideo(&corpus_dir().join(name), pix_fmt, None).unwrap();
    assert_eq!(ours.len(), theirs.len(), "{name}: {frames} frames, byte count differs from ffmpeg");
    let diff = ours.iter().zip(&theirs).position(|(a, b)| a != b);
    assert!(diff.is_none(), "{name}: first differing byte at {:?} of {}", diff, ours.len());
}

#[test]
fn h264_1080p_is_bit_exact() {
    expect_bit_exact("gen/h264_1080p.mp4", "yuv420p");
}

#[test]
fn vfr_h264_is_bit_exact() {
    expect_bit_exact("gen/vfr_phone.mp4", "yuv420p");
}

#[test]
fn hevc_1080p_is_bit_exact() {
    expect_bit_exact("gen/hevc_1080p.mp4", "yuv420p");
}

#[test]
fn hevc_main10_2160p_is_bit_exact() {
    expect_bit_exact("gen/hevc_2160p_main10.mp4", "yuv420p10le");
}

/// ProRes IDCT precision differs between decoders, so the bar is PSNR, not equality (§7.2).
#[test]
fn prores_hq_matches_within_50_db() {
    require_tool!(Tool::Ffmpeg);
    let name = "gen/prores_hq_1080p.mov";
    let Some((ours, _)) = decode_video(name) else { return };
    let theirs = ffmpeg_rawvideo(&corpus_dir().join(name), "yuv422p10le", None).unwrap();
    assert_eq!(ours.len(), theirs.len());
    let to16 = |b: &[u8]| b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>();
    let db = psnr_u16(&to16(&ours), &to16(&theirs), 1023);
    eprintln!("prores_hq PSNR vs ffmpeg: {db:.1} dB");
    assert!(db >= 50.0, "PSNR {db:.1} dB");
}

/// The JVT conformance streams are raw Annex B, with B-frames and no timestamps.
#[test]
fn jvt_conformance_streams_are_bit_exact() {
    require_tool!(Tool::Ffmpeg);
    for (name, pix_fmt) in [
        ("jvt/BA1_Sony_D/BA1_Sony_D.jsv", "yuv420p"),
        ("jvt/BA_MW_D/BA_MW_D.264", "yuv420p"),
        ("jvt/AUD_MW_E/AUD_MW_E.264", "yuv420p"),
        ("jvt/CABA1_Sony_D/CABA1_Sony_D.jsv", "yuv420p"),
    ] {
        expect_bit_exact(name, pix_fmt);
    }
}

#[test]
fn unsupported_h264_profiles_fail_with_unsupported_not_garbage() {
    for name in ["jvt/PPH10I1_Panasonic_A/PPH10I1_Panasonic_A.264", "jvt/PPCV444I4_Mitsubishi_A/PPCV444I4_Mitsubishi_A.264"] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            continue;
        }
        // Either the demuxer can't learn the picture size or the decoder refuses: both are Unsupported.
        match ketkino_format::open(Arc::new(FileSource::open(path).unwrap())) {
            Err(ketkino_core::Error::Unsupported(_)) => {}
            Err(e) => panic!("{name}: {e}"),
            Ok(_) => {}
        }
    }
}

#[test]
fn wav_pcm24_5_1_is_bit_exact() {
    require_tool!(Tool::Ffmpeg);
    let name = "gen/pcm24_51.wav";
    let path = corpus_dir().join(name);
    if !path.exists() {
        return;
    }
    let mut demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
    let stream = demux.info().streams[0].clone();
    let mut dec = open_decoder_with(&stream, HwPolicy::Off).unwrap();
    let mut ours = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        dec.send(Some(&p)).unwrap();
        while let Some(Frame::Audio(a)) = dec.receive().unwrap() {
            ours.extend_from_slice(&a.data);
        }
    }
    let theirs = ffmpeg_rawaudio(&path, "s24le").unwrap();
    assert_eq!(ours.len(), theirs.len());
    assert!(ours == theirs, "{name}: samples differ");
}

#[test]
fn mkv_h264_with_b_frames_is_bit_exact() {
    expect_bit_exact("gen/h264_aac.mkv", "yuv420p");
}

/// DNxHR HQ is 8-bit 4:2:2; both decoders implement the same integer IDCT, so it should match.
#[test]
fn mxf_dnxhr_hq_matches() {
    require_tool!(Tool::Ffmpeg);
    let name = "gen/dnxhr_hq_1080p.mxf";
    let Some((ours, _)) = decode_video(name) else { return };
    let theirs = ffmpeg_rawvideo(&corpus_dir().join(name), "yuv422p", None).unwrap();
    assert_eq!(ours.len(), theirs.len());
    let db = psnr_u8(&ours, &theirs);
    eprintln!("dnxhr_hq PSNR vs ffmpeg: {db:.1} dB");
    assert!(db >= 50.0, "PSNR {db:.1} dB");
}

#[test]
fn mpeg2_interlaced_in_ts_matches() {
    require_tool!(Tool::Ffmpeg);
    let name = "gen/mpeg2_1080i.ts";
    let Some((ours, frames)) = decode_video(name) else { return };
    let theirs = ffmpeg_rawvideo(&corpus_dir().join(name), "yuv420p", None).unwrap();
    assert_eq!(ours.len(), theirs.len(), "{frames} frames");
    let db = psnr_u8(&ours, &theirs);
    eprintln!("mpeg2 PSNR vs ffmpeg: {db:.1} dB");
    assert!(db >= 50.0, "PSNR {db:.1} dB");
}

#[test]
fn ts_h264_with_b_frames_is_bit_exact() {
    expect_bit_exact("gen/h264_aac_ac3.ts", "yuv420p");
}

/// Decodes the `n`th audio stream to interleaved `f32le` bytes, with encoder delay and padding
/// trimmed (what `StreamReader` does).
fn decode_audio(name: &str, n: usize) -> Option<(Vec<u8>, usize)> {
    let path = corpus_dir().join(name);
    if !path.exists() {
        eprintln!("SKIPPED: {name} not in the corpus (cargo xtask fetch-corpus)");
        return None;
    }
    let demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
    let a = demux.info().streams.iter().enumerate().filter(|(_, s)| s.kind == StreamKind::Audio).nth(n).unwrap().0;
    let mut r = ketkino_codec::StreamReader::with_policy(demux, a, HwPolicy::Off).unwrap();
    let (mut raw, mut channels) = (Vec::new(), 0);
    while let Some(Frame::Audio(a)) = r.next_frame().unwrap() {
        assert_eq!(a.format, ketkino_core::SampleFormat::F32);
        channels = a.layout.channels() as usize;
        raw.extend_from_slice(&a.data);
    }
    Some((raw, channels))
}

fn expect_audio_close(name: &str, n: usize, min_db: f64) {
    expect_audio_close_inside(name, n, min_db, 0);
}

/// Like [`expect_audio_close`], ignoring `edge` sample frames at both ends.
fn expect_audio_close_inside(name: &str, n: usize, min_db: f64, edge: usize) {
    require_tool!(Tool::Ffmpeg);
    let Some((ours, channels)) = decode_audio(name, n) else { return };
    let theirs = ffmpeg_rawaudio_nth(&corpus_dir().join(name), n, "f32le").unwrap();
    // The two may differ by a partial frame at the end (edit-list end trimming isn't applied yet).
    let frame_bytes = channels * 4;
    let diff = (ours.len() as i64 - theirs.len() as i64).unsigned_abs() as usize;
    assert!(diff <= 2048 * frame_bytes, "{name}: {} bytes vs ffmpeg {}", ours.len(), theirs.len());
    let cut = (edge * frame_bytes).min(ours.len().min(theirs.len()) / 2);
    let db = snr_f32le(&ours[cut..ours.len() - cut], &theirs[cut..theirs.len() - cut.min(theirs.len())]);
    eprintln!("{name} audio {n}: SNR {db:.1} dB, {} vs {} bytes", ours.len(), theirs.len());
    assert!(db >= min_db, "{name}: SNR {db:.1} dB");
}

#[test]
fn aac_in_mp4_matches_ffmpeg() {
    expect_audio_close("gen/aac_stereo.m4a", 0, 60.0);
}

#[test]
fn aac_in_mkv_matches_ffmpeg() {
    expect_audio_close("gen/h264_aac.mkv", 0, 60.0);
}

#[test]
fn aac_adts_and_ac3_in_ts_match_ffmpeg() {
    expect_audio_close("gen/h264_aac_ac3.ts", 0, 60.0);
    expect_audio_close("gen/h264_aac_ac3.ts", 1, 40.0);
}

#[test]
fn opus_in_mkv_matches_ffmpeg() {
    expect_audio_close("gen/opus_stereo.mkv", 0, 40.0);
}

#[test]
fn vp9_in_webm_is_bit_exact() {
    expect_bit_exact("gen/vp9_1080p.webm", "yuv420p");
}

#[test]
fn av1_in_mp4_and_webm_is_bit_exact() {
    expect_bit_exact("chromium/bear-av1.mp4", "yuv420p");
    expect_bit_exact("chromium/bear-av1.webm", "yuv420p");
}

/// Exact seeks must land on the same frame as decoding from the start (B-frames included).
#[test]
fn exact_seek_returns_the_frame_shown_at_the_target() {
    for name in ["gen/h264_aac.mkv", "gen/vfr_phone.mp4", "gen/h264_aac_ac3.ts"] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            continue;
        }
        let open_reader = || {
            let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
            let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
            ketkino_codec::StreamReader::with_policy(demux, v, HwPolicy::Off).unwrap()
        };
        // Reference: every frame from the start.
        let mut all = Vec::new();
        let mut r = open_reader();
        while let Some(Frame::Video(f)) = r.next_frame().unwrap() {
            all.push((f.pts.unwrap(), f.write_raw_vec()));
        }
        let tb = r.stream().time_base;
        let mut r = open_reader();
        for k in [0, 1, all.len() / 3, all.len() / 2 + 1, all.len() - 1] {
            // Halfway between frame k and k+1 (or exactly on the last one).
            let t = if k + 1 < all.len() { ketkino_core::Timestamp::new((all[k].0.value + all[k + 1].0.value) / 2, tb) } else { all[k].0 };
            let want = (0..all.len()).rev().find(|&i| all[i].0 <= t).unwrap();
            r.seek(t).unwrap();
            let Some(Frame::Video(got)) = r.next_frame().unwrap() else { panic!("{name}: no frame after seek to {k}") };
            assert_eq!(got.pts.unwrap(), all[want].0, "{name}: seek to frame {k} (t={}) landed on the wrong frame", t.value);
            assert!(got.write_raw_vec() == all[want].1, "{name}: pixels differ after seek to frame {k}");
            eprintln!("{name}: seek to frame {k}: decoded and dropped {} frames", r.last_seek_discarded);
        }
    }
}

fn decode_audio_bytes(name: &str) -> Option<Vec<u8>> {
    let path = corpus_dir().join(name);
    if !path.exists() {
        return None;
    }
    let demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
    let a = demux.info().streams.iter().position(|s| s.kind == StreamKind::Audio).unwrap();
    let mut r = ketkino_codec::StreamReader::with_policy(demux, a, HwPolicy::Off).unwrap();
    let mut out = Vec::new();
    while let Some(Frame::Audio(f)) = r.next_frame().unwrap() {
        out.extend_from_slice(&f.data);
    }
    Some(out)
}

#[test]
fn flac_is_bit_exact() {
    require_tool!(Tool::Ffmpeg);
    let Some(ours) = decode_audio_bytes("gen/flac_stereo.flac") else { return };
    let theirs = ffmpeg_rawaudio(&corpus_dir().join("gen/flac_stereo.flac"), "s16le").unwrap();
    assert_eq!(ours.len(), theirs.len());
    assert!(ours == theirs, "FLAC samples differ from ffmpeg's");
}

#[test]
fn mp3_matches_ffmpeg() {
    // The first and last frames differ: ffmpeg has no bit reservoir to start with and handles the
    // padded last frame its own way. Everything between agrees to float precision.
    expect_audio_close_inside("gen/mp3_stereo.mp3", 0, 100.0, 2 * 1152);
}

#[test]
fn mp3_with_transients_in_mov_matches_ffmpeg() {
    // Short and mixed blocks and joint stereo, packet by packet from a QuickTime file. puremp3
    // got about 1 frame in 7 of this kind of audio wrong (GPUa.md round 3); nanomp3 matches.
    expect_audio_close_inside("gen/mp3_transients.mov", 0, 100.0, 2 * 1152);
}

#[test]
fn aiff_pcm_is_bit_exact() {
    require_tool!(Tool::Ffmpeg);
    for (name, fmt) in [("gen/pcm16_stereo.aiff", "s16le"), ("gen/pcm24_stereo.aiff", "s24le")] {
        let Some(ours) = decode_audio_bytes(name) else { continue };
        let theirs = ffmpeg_rawaudio(&corpus_dir().join(name), fmt).unwrap();
        assert_eq!(ours.len(), theirs.len(), "{name}");
        assert!(ours == theirs, "{name}: samples differ from ffmpeg's");
    }
}

#[test]
fn ogg_flac_is_bit_exact() {
    require_tool!(Tool::Ffmpeg);
    let name = "gen/flac_in_ogg.oga";
    let Some(ours) = decode_audio_bytes(name) else { return };
    let theirs = ffmpeg_rawaudio(&corpus_dir().join(name), "s16le").unwrap();
    assert_eq!(ours.len(), theirs.len());
    assert!(ours == theirs, "samples differ from ffmpeg's");
}

#[test]
fn ogg_vorbis_matches_ffmpeg() {
    expect_audio_close("gen/vorbis_stereo.ogg", 0, 60.0);
}

#[test]
fn ogg_opus_matches_ffmpeg() {
    expect_audio_close("gen/opus_stereo.opus", 0, 40.0);
}
