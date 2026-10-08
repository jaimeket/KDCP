//! Round-trip tests through the real OpenJPEG encoder and decoder.

use kdcp_core::FrameRate;
use kdcp_j2k::inspect::{dci_violations, parse};
use kdcp_j2k::{J2kDecoder, J2kEncoder, J2kParams, OpenJpeg, Xyz12Image};

/// A smooth gradient with a sharp edge: realistic enough to exercise rate control.
fn test_frame(w: u32, h: u32) -> Xyz12Image {
    let mut img = Xyz12Image::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 3) as usize;
            let base = (x * 4095 / w) as u16;
            let edge = if (x / 64 + y / 64) % 2 == 0 { 0 } else { 600 };
            let d = img.data_mut();
            d[i] = base.saturating_sub(edge);
            d[i + 1] = ((y * 4095 / h) as u16).max(edge);
            d[i + 2] = 2000;
        }
    }
    img
}

#[test]
fn flat_2k_frame_is_dci_conformant_and_round_trips() {
    let frame = test_frame(1998, 1080);
    let params = J2kParams::cinema_2k(150, FrameRate::FPS_24);
    let j2c = OpenJpeg.encode(&frame, &params).unwrap();

    let info = parse(&j2c).unwrap();
    assert_eq!((info.width, info.height, info.rsiz), (1998, 1080, 3));
    assert_eq!(info.decomposition_levels, 5);
    assert_eq!(dci_violations(&info, &params), Vec::<String>::new());

    let decoded = OpenJpeg.decode(&j2c, 0).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (1998, 1080));
    let mse: f64 = frame
        .data()
        .iter()
        .zip(decoded.data())
        .map(|(&a, &b)| (a as f64 - b as f64).powi(2))
        .sum::<f64>()
        / frame.data().len() as f64;
    let psnr = 10.0 * (4095.0f64.powi(2) / mse).log10();
    assert!(psnr > 40.0, "PSNR {psnr:.1} dB");
}

#[test]
fn low_bitrate_respects_the_byte_budget() {
    let frame = test_frame(2048, 858);
    let params = J2kParams::cinema_2k(30, FrameRate::FPS_24);
    let j2c = OpenJpeg.encode(&frame, &params).unwrap();
    assert!(
        j2c.len() <= params.max_codestream_bytes(),
        "{} bytes",
        j2c.len()
    );
}

#[test]
fn reduce_halves_the_size() {
    let frame = test_frame(1998, 1080);
    let j2c = OpenJpeg
        .encode(&frame, &J2kParams::cinema_2k(100, FrameRate::FPS_24))
        .unwrap();
    let half = OpenJpeg.decode(&j2c, 1).unwrap();
    assert_eq!((half.width(), half.height()), (999, 540));
}

#[test]
fn rejects_oversized_frames_for_2k() {
    let frame = Xyz12Image::new(3996, 2160);
    assert!(
        OpenJpeg
            .encode(&frame, &J2kParams::cinema_2k(150, FrameRate::FPS_24))
            .is_err()
    );
}

#[test]
fn flat_4k_uses_six_levels() {
    let frame = test_frame(3996, 2160);
    let params = J2kParams::cinema_4k(250, FrameRate::FPS_24);
    let j2c = OpenJpeg.encode(&frame, &params).unwrap();
    let info = parse(&j2c).unwrap();
    assert_eq!((info.rsiz, info.decomposition_levels), (4, 6));
    assert_eq!(dci_violations(&info, &params), Vec::<String>::new());
}

#[test]
fn garbage_input_is_an_error_not_a_crash() {
    assert!(OpenJpeg.decode(b"not a codestream at all", 0).is_err());
}
