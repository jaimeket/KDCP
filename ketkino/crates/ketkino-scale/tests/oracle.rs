//! Our YUV to RGB against ffmpeg's swscale on decoded corpus frames.

use ketkino_codec::{Frame, StreamReader};
use ketkino_core::{ColourMatrix, ColourRange, FileSource, PixelFormat, StreamKind};
use ketkino_scale::{ConvertOptions, Filter, convert};
use ketkino_testkit::{Tool, corpus_dir, ffmpeg_rawvideo_vf, psnr_u16, require_tool};
use std::sync::Arc;

fn first_frame(name: &str) -> Option<ketkino_core::VideoFrame> {
    let path = corpus_dir().join(name);
    if !path.exists() {
        eprintln!("SKIPPED: {name} not in the corpus (cargo xtask fetch-corpus)");
        return None;
    }
    let demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
    let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
    match StreamReader::with_policy(demux, v, ketkino_codec::HwPolicy::Off).unwrap().next_frame().unwrap() {
        Some(Frame::Video(f)) => Some(f),
        _ => None,
    }
}

fn to16(b: &[u8]) -> Vec<u16> {
    b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()
}

/// Returns PSNR (16-bit peak) of our RGB48 against swscale's, both told the matrix is BT.709 and
/// the range is limited.
fn compare_full(name: &str, flags: &str, siting: ketkino_scale::ChromaSiting) -> Option<f64> {
    let f = first_frame(name)?;
    let ours = convert(
        &f,
        &ConvertOptions { matrix: Some(ColourMatrix::Bt709), range: Some(ColourRange::Limited), filter: Filter::Bicubic, siting, ..Default::default() },
    )
    .unwrap();
    assert_eq!(ours.format, PixelFormat::Rgb48);
    let vf = format!("scale=flags={flags}:in_color_matrix=bt709:in_range=tv:out_range=pc");
    let theirs = ffmpeg_rawvideo_vf(&corpus_dir().join(name), &vf, "rgb48le", Some(1)).unwrap();
    let ours = ours.write_raw_vec();
    assert_eq!(ours.len(), theirs.len(), "{name}");
    Some(psnr_u16(&to16(&ours), &to16(&theirs), 65535))
}

/// swscale assumes chroma sits between luma pairs unless told otherwise, so we compare against
/// it with `ChromaSiting::Centre`; our default (`Left`) is what MPEG-2, H.264 and HEVC specify.
///
/// With chroma at full resolution (4:4:4) the colour maths alone is compared: those agree to
/// 56 dB, the limit of swscale's own 15-bit intermediate precision.
#[test]
fn yuv_to_rgb48_matches_swscale() {
    require_tool!(Tool::Ffmpeg);
    use ketkino_scale::ChromaSiting::Centre;
    let cases = [
        // (file, swscale flags, floor in dB)
        ("gen/prores_4444_1080p.mov", "bilinear+accurate_rnd+full_chroma_int", 50.0),
        ("gen/clean_prores_422.mov", "bilinear+accurate_rnd+full_chroma_int", 50.0),
        ("gen/clean_h264_1080p.mp4", "bicubic+accurate_rnd+full_chroma_int", 40.0),
        ("gen/hevc_2160p_main10.mp4", "bicubic+accurate_rnd+full_chroma_int", 30.0),
    ];
    for (name, flags, floor) in cases {
        let Some(db) = compare_full(name, flags, Centre) else { continue };
        eprintln!("{name}: {db:.1} dB vs swscale ({flags})");
        assert!(db >= floor, "{name}: {db:.1} dB");
    }
}

/// ProRes 4444 carries alpha; the converted RGBA must match swscale's, alpha included.
#[test]
fn yuva_alpha_matches_swscale() {
    require_tool!(Tool::Ffmpeg);
    use ketkino_scale::ChromaSiting::Centre;
    let name = "fuzz/prores4444.mov";
    let Some(f) = first_frame(name) else { return };
    assert_eq!(f.format, PixelFormat::Yuva444p12);
    let ours = convert(
        &f,
        &ConvertOptions {
            format: PixelFormat::Rgba64,
            matrix: Some(ColourMatrix::Bt709),
            range: Some(ColourRange::Limited),
            siting: Centre,
            ..Default::default()
        },
    )
    .unwrap()
    .write_raw_vec();
    let vf = "scale=flags=bilinear+accurate_rnd+full_chroma_int:in_color_matrix=bt709:in_range=tv:out_range=pc";
    let theirs = ffmpeg_rawvideo_vf(&corpus_dir().join(name), vf, "rgba64le", Some(1)).unwrap();
    assert_eq!(ours.len(), theirs.len());
    let (a, b) = (to16(&ours), to16(&theirs));
    let alpha = |v: &[u16]| v.as_chunks::<4>().0.iter().map(|p| p[3]).collect::<Vec<_>>();
    let (aa, ab) = (alpha(&a), alpha(&b));
    let worst = aa.iter().zip(&ab).map(|(x, y)| (*x as i32 - *y as i32).abs()).max().unwrap();
    eprintln!("alpha: worst difference {worst} of 65535; colour PSNR {:.1} dB", psnr_u16(&a, &b, 65535));
    assert!(worst <= 40, "alpha differs by {worst}");
    assert!(psnr_u16(&a, &b, 65535) >= 45.0);
}

/// RGB to YUV against swscale (chroma filters differ: it box-filters, we follow the siting).
#[test]
fn rgb_to_yuv_matches_swscale() {
    require_tool!(Tool::Ffmpeg);
    let Some(rgb) = first_frame("images/png8/f_0001.png") else { return };
    let path = corpus_dir().join("images/png8/f_0001.png");
    for (fmt, pix, floor) in
        [(PixelFormat::Yuv444p10, "yuv444p10le", 55.0), (PixelFormat::Yuv422p10, "yuv422p10le", 45.0), (PixelFormat::Yuv420p8, "yuv420p", 40.0)]
    {
        let ours = convert(
            &rgb,
            &ConvertOptions { format: fmt, matrix: Some(ColourMatrix::Bt709), siting: ketkino_scale::ChromaSiting::Centre, ..Default::default() },
        )
        .unwrap();
        let vf = "scale=flags=bilinear+accurate_rnd+full_chroma_int:in_range=pc:out_color_matrix=bt709:out_range=tv";
        let theirs = ffmpeg_rawvideo_vf(&path, vf, pix, Some(1)).unwrap();
        let ours = ours.write_raw_vec();
        assert_eq!(ours.len(), theirs.len(), "{fmt:?}");
        let db = if fmt.bytes_per_sample() == 2 {
            psnr_u16(&to16(&ours), &to16(&theirs), (1 << fmt.bit_depth()) - 1)
        } else {
            ketkino_testkit::psnr_u8(&ours, &theirs)
        };
        eprintln!("rgb -> {fmt:?}: {db:.1} dB vs swscale");
        assert!(db >= floor, "{fmt:?}: {db:.1} dB");
    }
}
