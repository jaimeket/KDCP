use ketkino_core::{ColourInfo, ColourMatrix, ColourRange, PixelFormat, Rational, VideoFrame};
use ketkino_scale::{ConvertOptions, Filter, convert};

fn flat(format: PixelFormat, w: u32, h: u32, y: u16, u: u16, v: u16, colour: ColourInfo) -> VideoFrame {
    let mut f = VideoFrame::alloc(w, h, format, colour);
    let wide = format.bytes_per_sample() == 2;
    let planes = match &mut f.data {
        ketkino_core::FrameData::Cpu(p) => p,
        _ => unreachable!(),
    };
    for (i, p) in planes.0.iter_mut().enumerate() {
        let val = [y, u, v][i];
        if wide {
            p.data.as_chunks_mut::<2>().0.iter_mut().for_each(|c| *c = val.to_le_bytes());
        } else {
            p.data.fill(val as u8);
        }
    }
    f
}

fn px16(f: &VideoFrame, x: usize, y: usize) -> [u16; 3] {
    let p = &f.cpu_planes().unwrap().0[0];
    let o = y * p.stride + x * 6;
    [0, 2, 4].map(|k| u16::from_le_bytes([p.data[o + k], p.data[o + k + 1]]))
}

#[test]
fn limited_range_black_grey_white() {
    let c = ColourInfo::BT709_LIMITED;
    let rgb = |y: u16| px16(&convert(&flat(PixelFormat::Yuv420p8, 8, 8, y, 128, 128, c), &ConvertOptions::default()).unwrap(), 3, 3);
    assert_eq!(rgb(16), [0, 0, 0]);
    assert_eq!(rgb(235), [65535, 65535, 65535]);
    // (126 - 16) / 219 of full scale.
    let mid = (110.0f64 / 219.0 * 65535.0).round() as u16;
    assert_eq!(rgb(126), [mid; 3]);
    // Below black and above white clip rather than wrap.
    assert_eq!(rgb(0), [0, 0, 0]);
    assert_eq!(rgb(255), [65535, 65535, 65535]);
}

#[test]
fn ten_bit_limited_matches_eight_bit() {
    let c = ColourInfo::BT709_LIMITED;
    let a = convert(&flat(PixelFormat::Yuv422p10, 8, 4, 126 * 4, 128 * 4, 128 * 4, c), &ConvertOptions::default()).unwrap();
    let b = convert(&flat(PixelFormat::Yuv422p8, 8, 4, 126, 128, 128, c), &ConvertOptions::default()).unwrap();
    assert_eq!(px16(&a, 1, 1), px16(&b, 1, 1));
}

#[test]
fn full_range_is_not_stretched() {
    let c = ColourInfo { range: ColourRange::Full, ..ColourInfo::BT709_LIMITED };
    let f = convert(&flat(PixelFormat::Yuv444p8, 4, 4, 255, 128, 128, c), &ConvertOptions::default()).unwrap();
    assert_eq!(px16(&f, 0, 0), [65535; 3]);
    let f = convert(&flat(PixelFormat::Yuv444p8, 4, 4, 16, 128, 128, c), &ConvertOptions::default()).unwrap();
    assert_eq!(px16(&f, 0, 0)[0], (16.0f64 / 255.0 * 65535.0).round() as u16);
}

#[test]
fn matrices_differ_for_saturated_colours() {
    // Y=63 U=102 V=240 is roughly pure red in BT.709 limited range.
    let mk = |m| {
        let c = ColourInfo { matrix: m, ..ColourInfo::BT709_LIMITED };
        px16(&convert(&flat(PixelFormat::Yuv444p8, 4, 4, 63, 102, 240, c), &ConvertOptions::default()).unwrap(), 1, 1)
    };
    let r709 = mk(ColourMatrix::Bt709);
    assert!(r709[0] > 62000 && r709[1] < 2500 && r709[2] < 2500, "{r709:?}");
    assert_ne!(mk(ColourMatrix::Bt601), r709);
    assert_ne!(mk(ColourMatrix::Bt2020Ncl), r709);
}

#[test]
fn unspecified_matrix_follows_height() {
    let c = ColourInfo::default();
    let hd = convert(&flat(PixelFormat::Yuv444p8, 4, 720, 63, 102, 240, c), &ConvertOptions::default()).unwrap();
    let hd709 = convert(&flat(PixelFormat::Yuv444p8, 4, 720, 63, 102, 240, ColourInfo::BT709_LIMITED), &ConvertOptions::default()).unwrap();
    assert_eq!(px16(&hd, 0, 0), px16(&hd709, 0, 0));
    let sd = convert(&flat(PixelFormat::Yuv444p8, 4, 576, 63, 102, 240, c), &ConvertOptions::default()).unwrap();
    assert_ne!(px16(&sd, 0, 0), px16(&hd709, 0, 0));
}

#[test]
fn odd_sizes_and_chroma_edges_do_not_panic() {
    for (w, h) in [(1, 1), (3, 5), (17, 9), (2, 2), (1921, 3)] {
        for fmt in [PixelFormat::Yuv420p8, PixelFormat::Yuv422p10, PixelFormat::Yuv444p12, PixelFormat::Nv12, PixelFormat::P010, PixelFormat::Gray8] {
            let f = VideoFrame::alloc(w, h, fmt, ColourInfo::BT709_LIMITED);
            let out = convert(&f, &ConvertOptions::default()).unwrap();
            assert_eq!((out.width, out.height), (w, h));
            let scaled = convert(&f, &ConvertOptions { size: Some((w.div_ceil(2), h.div_ceil(2))), filter: Filter::Lanczos3, ..Default::default() }).unwrap();
            assert_eq!(scaled.width, w.div_ceil(2));
        }
    }
}

#[test]
fn nv12_and_p010_match_planar() {
    // Same picture in planar and biplanar layouts must convert identically.
    let c = ColourInfo::BT709_LIMITED;
    let mut planar = VideoFrame::alloc(6, 4, PixelFormat::Yuv420p8, c);
    let mut nv = VideoFrame::alloc(6, 4, PixelFormat::Nv12, c);
    let mut p10 = VideoFrame::alloc(6, 4, PixelFormat::P010, c);
    let (ketkino_core::FrameData::Cpu(pp), ketkino_core::FrameData::Cpu(np), ketkino_core::FrameData::Cpu(tp)) =
        (&mut planar.data, &mut nv.data, &mut p10.data)
    else {
        unreachable!()
    };
    for i in 0..24 {
        let v = (30 + i * 7) as u8;
        pp.0[0].data[i] = v;
        np.0[0].data[i] = v;
        tp.0[0].data[i * 2..i * 2 + 2].copy_from_slice(&((v as u16) << 8).to_le_bytes());
    }
    for i in 0..6 {
        let (u, v) = ((60 + i * 20) as u8, (200 - i * 15) as u8);
        pp.0[1].data[i] = u;
        pp.0[2].data[i] = v;
        np.0[1].data[i * 2] = u;
        np.0[1].data[i * 2 + 1] = v;
        tp.0[1].data[i * 4..i * 4 + 2].copy_from_slice(&((u as u16) << 8).to_le_bytes());
        tp.0[1].data[i * 4 + 2..i * 4 + 4].copy_from_slice(&((v as u16) << 8).to_le_bytes());
    }
    let o = ConvertOptions::default();
    let (a, b, d) = (convert(&planar, &o).unwrap(), convert(&nv, &o).unwrap(), convert(&p10, &o).unwrap());
    assert_eq!(a.cpu_planes().unwrap().0[0].data, b.cpu_planes().unwrap().0[0].data);
    assert_eq!(a.cpu_planes().unwrap().0[0].data, d.cpu_planes().unwrap().0[0].data);
}

#[test]
fn rgb_formats_and_alpha() {
    let c = ColourInfo::BT709_LIMITED;
    let yuv = flat(PixelFormat::Yuv444p8, 4, 4, 126, 128, 128, c);
    let a = convert(&yuv, &ConvertOptions { format: PixelFormat::Rgba8, ..Default::default() }).unwrap();
    let p = &a.cpu_planes().unwrap().0[0].data;
    assert_eq!(p[3], 255);
    assert_eq!(p[0], (110.0f64 / 219.0 * 255.0).round() as u8);
    // RGB in, RGB out at another depth; scaled flat colour stays flat.
    let rgb = convert(&yuv, &ConvertOptions { format: PixelFormat::Rgb8, ..Default::default() }).unwrap();
    let up = convert(&rgb, &ConvertOptions { format: PixelFormat::Rgba64, size: Some((9, 7)), ..Default::default() }).unwrap();
    let q = &up.cpu_planes().unwrap().0[0].data;
    assert_eq!(u16::from_le_bytes([q[0], q[1]]), u16::from(rgb.cpu_planes().unwrap().0[0].data[0]) * 257);
    assert_eq!(u16::from_le_bytes([q[6], q[7]]), 65535);
    let _ = Rational::ZERO;
}

#[test]
fn crop_converts_the_same_pixels_as_the_whole_frame() {
    let c = ColourInfo::BT709_LIMITED;
    for format in [PixelFormat::Yuv420p8, PixelFormat::Yuv422p10, PixelFormat::Nv12, PixelFormat::Yuv444p8] {
        let mut f = VideoFrame::alloc(64, 48, format, c);
        let wide = format.bytes_per_sample() == 2;
        let ketkino_core::FrameData::Cpu(p) = &mut f.data else { unreachable!() };
        for (i, pl) in p.0.iter_mut().enumerate() {
            for (k, b) in pl.data.iter_mut().enumerate() {
                *b = if wide && k % 2 == 1 { (k / 7 + i) as u8 & 1 } else { ((k * 13 + i * 40) % 200) as u8 + 20 };
            }
        }
        let full = convert(&f, &ConvertOptions::default()).unwrap();
        let (x, y, w, h) = (16u32, 8u32, 32u32, 24u32);
        let part = convert(&f, &ConvertOptions { crop: Some((x, y, w, h)), ..Default::default() }).unwrap();
        assert_eq!((part.width, part.height), (w, h));
        // Away from the crop's own edge (where chroma has no neighbour to blend with) the pixels agree.
        for py in 2..h as usize - 2 {
            for px in 2..w as usize - 2 {
                assert_eq!(px16(&part, px, py), px16(&full, x as usize + px, y as usize + py), "{format:?} at {px},{py}");
            }
        }
        // Scaled, a cropped flat area stays flat.
        let k = 1u16 << (format.bit_depth() - 8);
        let flat = flat(format, 64, 48, 126 * k, 128 * k, 128 * k, c);
        let s = convert(&flat, &ConvertOptions { crop: Some((10, 6, 33, 21)), size: Some((11, 7)), filter: Filter::Lanczos3, ..Default::default() }).unwrap();
        let mid = (110.0f64 / 219.0 * 65535.0).round() as u16;
        assert!(px16(&s, 5, 3).iter().all(|v| v.abs_diff(mid) <= 1), "{format:?}");
    }
}
