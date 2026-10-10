//! Still images and sequences against ffmpeg.

use ketkino_codec::{Frame, HwPolicy, StreamReader};
use ketkino_core::{PixelFormat, StreamKind};
use ketkino_scale::{ConvertOptions, convert};
use ketkino_testkit::{Tool, corpus_dir, ffmpeg_rawvideo, psnr_u8, psnr_u16, require_tool};

fn frames(first: &str) -> Option<Vec<ketkino_core::VideoFrame>> {
    let path = corpus_dir().join(first);
    if !path.exists() {
        eprintln!("SKIPPED: {first} not in the corpus (cargo xtask fetch-corpus)");
        return None;
    }
    let demux = ketkino_format::open_path(&path).unwrap();
    let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
    let mut r = StreamReader::with_policy(demux, v, HwPolicy::Off).unwrap();
    let mut out = Vec::new();
    while let Some(Frame::Video(f)) = r.next_frame().unwrap() {
        out.push(f);
    }
    Some(out)
}

fn to16(b: &[u8]) -> Vec<u16> {
    b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()
}

#[test]
fn sequences_are_found_and_numbered() {
    let Some(f) = frames("images/png8/f_0001.png") else { return };
    assert_eq!(f.len(), 12, "0.5 s at 24 fps");
    assert_eq!((f[0].width, f[0].height, f[0].format), (320, 180, PixelFormat::Rgb8));
    let pts: Vec<i64> = f.iter().map(|f| f.pts.unwrap().value).collect();
    assert_eq!(pts, (0..12).collect::<Vec<_>>());
}

#[test]
fn png_and_tiff_are_bit_exact() {
    require_tool!(Tool::Ffmpeg);
    for (first, pix_fmt, format) in [
        ("images/png8/f_0001.png", "rgb24", PixelFormat::Rgb8),
        ("images/png16/f_0001.png", "rgb48le", PixelFormat::Rgb48),
        ("images/tiff16/f_0001.tif", "rgb48le", PixelFormat::Rgb48),
        ("images/dpx16/f_0001.dpx", "rgb48le", PixelFormat::Rgb48),
    ] {
        let Some(f) = frames(first) else { continue };
        assert_eq!(f[0].format, format, "{first}");
        let theirs = ffmpeg_rawvideo(&corpus_dir().join(first), pix_fmt, Some(1)).unwrap();
        assert!(f[0].write_raw_vec() == theirs, "{first}: pixels differ from ffmpeg's");
    }
}

#[test]
fn jpeg_is_close() {
    require_tool!(Tool::Ffmpeg);
    let Some(f) = frames("images/jpeg/f_0001.jpg") else { return };
    let vf = "scale=flags=bicubic+accurate_rnd+full_chroma_int";
    let theirs = ketkino_testkit::ffmpeg_rawvideo_vf(&corpus_dir().join("images/jpeg/f_0001.jpg"), vf, "rgb24", Some(1)).unwrap();
    let db = psnr_u8(&f[0].write_raw_vec(), &theirs);
    eprintln!("jpeg PSNR vs ffmpeg: {db:.1} dB");
    assert!(db >= 35.0, "{db:.1} dB");
}

#[test]
fn dpx_10_bit_matches() {
    require_tool!(Tool::Ffmpeg);
    let Some(f) = frames("images/dpx10/f_0001.dpx") else { return };
    assert_eq!(f[0].format, PixelFormat::Rgb48);
    let theirs = ffmpeg_rawvideo(&corpus_dir().join("images/dpx10/f_0001.dpx"), "rgb48le", Some(1)).unwrap();
    let db = psnr_u16(&to16(&f[0].write_raw_vec()), &to16(&theirs), 65535);
    eprintln!("dpx 10-bit PSNR vs ffmpeg: {db:.1} dB");
    assert!(db >= 60.0, "{db:.1} dB");
    // And it converts onward like any other RGB frame.
    assert!(convert(&f[0], &ConvertOptions { format: PixelFormat::Rgba8, ..Default::default() }).is_ok());
}

#[test]
fn motion_jpeg_in_mov_is_close() {
    require_tool!(Tool::Ffmpeg);
    let Some(f) = frames("gen/mjpeg_720p.mov") else { return };
    assert_eq!(f.len(), 50);
    let vf = "scale=flags=bicubic+accurate_rnd+full_chroma_int";
    let theirs = ketkino_testkit::ffmpeg_rawvideo_vf(&corpus_dir().join("gen/mjpeg_720p.mov"), vf, "rgb24", Some(1)).unwrap();
    let db = psnr_u8(&f[0].write_raw_vec(), &theirs);
    eprintln!("mjpeg PSNR vs ffmpeg: {db:.1} dB");
    assert!(db >= 35.0, "{db:.1} dB");
}
