use ketkino_core::{ColourInfo, ColourMatrix, ColourRange, FrameData, PixelFormat, VideoFrame};
use ketkino_scale::{ChromaSiting, ConvertOptions, convert};

fn gradient(format: PixelFormat, w: u32, h: u32) -> VideoFrame {
    let mut f = VideoFrame::alloc(w, h, format, ColourInfo { range: ColourRange::Full, matrix: ColourMatrix::Identity, ..ColourInfo::BT709_LIMITED });
    let FrameData::Cpu(p) = &mut f.data else { unreachable!() };
    let ch = format.channels_in_plane(0);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let o = y * p.0[0].stride + x * ch;
            p.0[0].data[o] = (x * 255 / w as usize) as u8;
            p.0[0].data[o + 1] = (y * 255 / h as usize) as u8;
            p.0[0].data[o + 2] = 128;
        }
    }
    f
}

fn plane16(f: &VideoFrame, i: usize) -> Vec<u16> {
    let p = &f.cpu_planes().unwrap().0[i];
    if f.format.bytes_per_sample() == 1 {
        p.data.iter().map(|&b| b as u16).collect()
    } else {
        p.data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()
    }
}

#[test]
fn white_black_and_grey_land_on_the_legal_codes() {
    for (fmt, y_white, y_black, c_mid) in
        [(PixelFormat::Yuv420p8, 235, 16, 128), (PixelFormat::Yuv422p10, 940, 64, 512), (PixelFormat::Yuv444p12, 3760, 256, 2048)]
    {
        let mut rgb = VideoFrame::alloc(8, 4, PixelFormat::Rgb8, ColourInfo { range: ColourRange::Full, ..ColourInfo::BT709_LIMITED });
        let FrameData::Cpu(p) = &mut rgb.data else { unreachable!() };
        p.0[0].data.fill(255);
        let white = convert(&rgb, &ConvertOptions { format: fmt, ..Default::default() }).unwrap();
        assert_eq!(plane16(&white, 0)[0], y_white, "{fmt:?} white");
        assert_eq!(plane16(&white, 1)[0], c_mid);
        let FrameData::Cpu(p) = &mut rgb.data else { unreachable!() };
        p.0[0].data.fill(0);
        let black = convert(&rgb, &ConvertOptions { format: fmt, ..Default::default() }).unwrap();
        assert_eq!(plane16(&black, 0)[0], y_black, "{fmt:?} black");
        // A 4-line frame is SD-sized, so the untagged guess is BT.601.
        assert_eq!((white.colour.matrix, white.colour.range), (ColourMatrix::Bt601, ColourRange::Limited));
    }
}

#[test]
fn rgb_through_yuv_and_back_stays_close() {
    let rgb = gradient(PixelFormat::Rgb8, 64, 32);
    for (fmt, tol) in [(PixelFormat::Yuv444p10, 2i32), (PixelFormat::Yuv422p10, 8), (PixelFormat::Yuv420p8, 12)] {
        for siting in [ChromaSiting::Left, ChromaSiting::Centre] {
            let yuv = convert(&rgb, &ConvertOptions { format: fmt, siting, ..Default::default() }).unwrap();
            let back = convert(&yuv, &ConvertOptions { format: PixelFormat::Rgb8, siting, ..Default::default() }).unwrap();
            let (a, b) = (rgb.write_raw_vec(), back.write_raw_vec());
            // Interior only: chroma is blended with the picture edge.
            let worst = (0..32usize)
                .skip(2)
                .take(28)
                .flat_map(|y| (2..62usize).map(move |x| (y, x)))
                .flat_map(|(y, x)| (0..3).map(move |c| (y * 64 + x) * 3 + c))
                .map(|i| (a[i] as i32 - b[i] as i32).abs())
                .max()
                .unwrap();
            assert!(worst <= tol, "{fmt:?} {siting:?}: round trip off by {worst}");
        }
    }
}

#[test]
fn yuv_to_yuv_keeps_matrix_and_range() {
    let rgb = gradient(PixelFormat::Rgb8, 32, 16);
    let a = convert(&rgb, &ConvertOptions { format: PixelFormat::Yuv422p10, matrix: Some(ColourMatrix::Bt601), ..Default::default() }).unwrap();
    assert_eq!(a.colour.matrix, ColourMatrix::Bt601);
    let b = convert(&a, &ConvertOptions { format: PixelFormat::Yuv420p8, ..Default::default() }).unwrap();
    assert_eq!((b.colour.matrix, b.colour.range), (ColourMatrix::Bt601, ColourRange::Limited));
    // 10-bit luma 4x the 8-bit value, within the rounding of going through RGB.
    let (ya, yb) = (plane16(&a, 0), plane16(&b, 0));
    assert!(ya.iter().zip(&yb).all(|(p, q)| (*p as i32 - 4 * *q as i32).abs() <= 6));
}

#[test]
fn odd_sizes_work_for_every_subsampling() {
    for fmt in [PixelFormat::Yuv420p8, PixelFormat::Yuv422p10, PixelFormat::Yuv444p12] {
        for (w, h) in [(1, 1), (3, 5), (17, 9), (2, 2)] {
            let out = convert(&gradient(PixelFormat::Rgb8, w, h), &ConvertOptions { format: fmt, ..Default::default() }).unwrap();
            assert_eq!((out.width, out.height), (w, h));
            let (cw, ch) = fmt.plane_size(1, w, h);
            assert_eq!(plane16(&out, 1).len(), (cw * ch) as usize);
        }
    }
}
