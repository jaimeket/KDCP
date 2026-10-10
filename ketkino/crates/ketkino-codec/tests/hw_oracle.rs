//! VideoToolbox against the software decoders (macOS with a hardware decoder only).

use ketkino_codec::{Frame, HwPolicy, StreamReader};
use ketkino_core::{FileSource, PixelFormat, StreamKind, VideoFrame};
use ketkino_testkit::corpus_dir;
use std::sync::Arc;
use std::time::Instant;

fn reader(name: &str, policy: HwPolicy) -> Option<StreamReader> {
    let path = corpus_dir().join(name);
    if !path.exists() {
        eprintln!("SKIPPED: {name} not in the corpus (cargo xtask fetch-corpus)");
        return None;
    }
    let demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
    let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
    StreamReader::with_policy(demux, v, policy).ok()
}

/// Rewrites a biplanar frame (NV12, P010, NV16, P210) as the planar layout the software decoders
/// produce, so the two can be compared byte for byte.
fn to_planar(f: &VideoFrame) -> Vec<u8> {
    let planes = f.cpu_planes().unwrap();
    let (w, h) = (f.width as usize, f.height as usize);
    let wide = matches!(f.format, PixelFormat::P010 | PixelFormat::P210);
    let (cw, ch) = f.format.plane_size(1, f.width, f.height);
    let (cw, ch) = (cw as usize, ch as usize);
    let mut out = Vec::new();
    let shift = |s: u16| if wide { s >> 6 } else { s };
    let put = |out: &mut Vec<u8>, v: u16| if wide { out.extend_from_slice(&v.to_le_bytes()) } else { out.push(v as u8) };
    let bps = if wide { 2 } else { 1 };
    let get = |data: &[u8], i: usize| if wide { u16::from_le_bytes([data[i * 2], data[i * 2 + 1]]) } else { data[i] as u16 };
    let y = &planes.0[0];
    for r in 0..h {
        for c in 0..w {
            put(&mut out, shift(get(&y.data[r * y.stride..], c)));
        }
    }
    let uv = &planes.0[1];
    for chan in 0..2 {
        for r in 0..ch {
            let row = &uv.data[r * uv.stride..r * uv.stride + cw * 2 * bps];
            for c in 0..cw {
                put(&mut out, shift(get(row, c * 2 + chan)));
            }
        }
    }
    out
}

fn decode_all(r: &mut StreamReader) -> Vec<VideoFrame> {
    let mut v = Vec::new();
    let mut last = i64::MIN;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap() {
        let pts = f.pts.unwrap().value;
        assert!(pts > last, "frames out of display order ({pts} after {last})");
        last = pts;
        v.push(f);
    }
    v
}

fn hardware_matches_software(name: &str) {
    let Some(mut hw) = reader(name, HwPolicy::Required) else {
        eprintln!("{name}: no hardware decoder here, skipping");
        return;
    };
    let t = Instant::now();
    let hw_frames = decode_all(&mut hw);
    let hw_secs = t.elapsed().as_secs_f64();
    assert_eq!(hw.decoder_name(), "VideoToolbox", "{name}");
    let mut sw = reader(name, HwPolicy::Off).unwrap();
    let sw_frames = decode_all(&mut sw);
    assert_eq!(hw_frames.len(), sw_frames.len(), "{name}: frame count");
    let mut bad = None;
    for (i, (a, b)) in hw_frames.iter().zip(&sw_frames).enumerate() {
        assert_eq!(a.pts, b.pts, "{name}: frame {i} time");
        assert_eq!((a.width, a.height), (b.width, b.height), "{name}");
        if to_planar(a) != b.write_raw_vec() {
            bad.get_or_insert(i);
        }
    }
    eprintln!("{name}: {} frames in {hw_secs:.3} s on the hardware path, format {:?}", hw_frames.len(), hw_frames[0].format);
    assert!(bad.is_none(), "{name}: hardware output differs from software, first at frame {bad:?}");
}

#[test]
fn h264_matches_software() {
    hardware_matches_software("gen/h264_1080p.mp4");
}

#[test]
fn h264_with_b_frames_in_mkv_matches_software() {
    hardware_matches_software("gen/h264_aac.mkv");
}

#[test]
fn vfr_h264_matches_software() {
    hardware_matches_software("gen/vfr_phone.mp4");
}

#[test]
fn hevc_matches_software() {
    hardware_matches_software("gen/hevc_1080p.mp4");
}

#[test]
fn hevc_main10_matches_software() {
    hardware_matches_software("gen/hevc_2160p_main10.mp4");
}
