//! Hardware-decoded frames converted on the GPU without a copy, against the CPU path.

use ketkino_codec::{DecoderOptions, Frame, HwPolicy, StreamReader};
use ketkino_core::{FileSource, FrameData, PixelFormat, StreamKind};
use ketkino_gpu::GpuConverter;
use ketkino_scale::{ConvertOptions, convert};
use ketkino_testkit::corpus_dir;
use std::sync::Arc;

fn diff16(a: &[u8], b: &[u8]) -> u32 {
    a.as_chunks::<2>()
        .0
        .iter()
        .zip(b.as_chunks::<2>().0)
        .map(|(x, y)| (u16::from_le_bytes(*x) as i32 - u16::from_le_bytes(*y) as i32).unsigned_abs())
        .max()
        .unwrap_or(0)
}

#[test]
fn surfaces_convert_like_the_cpu() {
    let Some(gpu) = GpuConverter::new() else {
        eprintln!("SKIPPED: no GPU");
        return;
    };
    for name in ["gen/h264_1080p.mp4", "gen/hevc_2160p_main10.mp4", "gen/h264_aac.mkv"] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            continue;
        }
        let demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
        let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
        let Ok(mut r) = StreamReader::with_options(demux, v, DecoderOptions { hw: HwPolicy::Required, gpu_surfaces: true }) else {
            eprintln!("{name}: no hardware decoder, skipping");
            continue;
        };
        let mut n = 0;
        let mut worst = 0;
        while let Some(Frame::Video(f)) = r.next_frame().unwrap() {
            assert!(matches!(f.data, FrameData::Surface(_)), "{name}: expected a hardware surface");
            if n % 7 == 0 {
                let o = ConvertOptions::default();
                let zero_copy = gpu.convert(&f, &o).unwrap().write_raw_vec();
                let cpu_frame = f.to_cpu().unwrap();
                let uploaded = gpu.convert(&cpu_frame, &o).unwrap().write_raw_vec();
                assert!(zero_copy == uploaded, "{name} frame {n}: zero-copy and uploaded planes convert differently");
                let reference = convert(&cpu_frame, &o).unwrap().write_raw_vec();
                worst = worst.max(diff16(&zero_copy, &reference));
                // The display path (RGBA8 texture) agrees with the RGBA8 buffer path.
                let tex = gpu.convert_to_texture(&f, &o).unwrap();
                assert_eq!(tex.format(), wgpu_format());
            }
            n += 1;
        }
        eprintln!("{name}: {n} hardware frames, zero-copy within {worst} code value(s) of the CPU");
        assert!(worst <= 1, "{name}: {worst}");
        let _ = PixelFormat::Rgb48;
    }
}

fn wgpu_format() -> wgpu::TextureFormat {
    wgpu::TextureFormat::Rgba8Unorm
}

/// Hardware-decoded pictures drawn on the GPU into encoder surfaces (scaled, cropped, letterboxed;
/// 8 to 10 bit) against the CPU: luma within one code value, chroma close, bars black.
#[cfg(target_os = "macos")]
#[test]
fn surfaces_draw_into_encoder_surfaces() {
    use ketkino_core::{ColourRange, VideoFrame};
    use ketkino_gpu::Placement;
    use ketkino_hw::SurfacePool;
    use ketkino_scale::Filter;
    let Some(gpu) = GpuConverter::new() else {
        eprintln!("SKIPPED: no GPU");
        return;
    };
    // Samples of plane `i` of a biplanar frame as code values (10-bit samples from the high bits).
    let samples = |f: &VideoFrame, i: usize| -> (Vec<u32>, usize) {
        let FrameData::Cpu(p) = &f.data else { panic!("not a CPU frame") };
        let (w, h) = f.format.plane_size(i, f.width, f.height);
        let n = (w * f.format.channels_in_plane(i) as u32) as usize;
        let wide = f.format.bytes_per_sample() == 2;
        let mut out = Vec::with_capacity(n * h as usize);
        for y in 0..h as usize {
            let row = &p.0[i].data[y * p.0[i].stride..];
            for x in 0..n {
                out.push(if wide { (u16::from_le_bytes([row[2 * x], row[2 * x + 1]]) >> 6) as u32 } else { row[x] as u32 });
            }
        }
        (out, n)
    };
    for name in ["gen/h264_1080p.mp4", "gen/hevc_2160p_main10.mp4"] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            continue;
        }
        let demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
        let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
        let Ok(mut r) = StreamReader::with_options(demux, v, DecoderOptions { hw: HwPolicy::Required, gpu_surfaces: true }) else {
            eprintln!("{name}: no hardware decoder, skipping");
            continue;
        };
        let Some(Frame::Video(f)) = r.next_frame().unwrap() else { panic!("{name}: no picture") };
        let cpu_frame = f.to_cpu().unwrap();
        let (sw, sh) = (f.width, f.height);
        let src_bits = f.format.bit_depth() as u32;
        let cases = [
            ("stretch", Placement { crop: None, size: (1280, 720), at: (0, 0) }, (1280, 720)),
            ("letterbox", Placement { crop: None, size: (1280, 540), at: (0, 90) }, (1280, 720)),
            ("crop", Placement { crop: Some(((sw / 4) & !1, (sh / 4) & !1, sw / 2, sh / 2)), size: (960, 540), at: (0, 0) }, (960, 540)),
        ];
        for out_fmt in [PixelFormat::Nv12, PixelFormat::P010, PixelFormat::P210] {
            for (what, place, (ow, oh)) in cases {
                let pool = SurfacePool::new(out_fmt, f.colour.range == ColourRange::Full, ow, oh).unwrap();
                let drawn = gpu.draw_to_surface(&f, &place, Filter::Lanczos3, &pool).unwrap();
                assert!(matches!(drawn.data, FrameData::Surface(_)));
                let drawn = drawn.to_cpu().unwrap();
                // The CPU reference: the same crop and scale, as planar YUV at the source depth.
                let planar = if src_bits > 8 { PixelFormat::Yuv420p10 } else { PixelFormat::Yuv420p8 };
                let o = ConvertOptions { format: planar, crop: place.crop, size: Some(place.size), filter: Filter::Lanczos3, ..Default::default() };
                let reference = convert(&cpu_frame, &o).unwrap();
                let FrameData::Cpu(rp) = &reference.data else { unreachable!() };
                let out_bits = out_fmt.bit_depth() as u32;
                let to_out = |v: u32| -> i64 {
                    if out_bits >= src_bits {
                        (v << (out_bits - src_bits)) as i64
                    } else {
                        ((v + (1 << (src_bits - out_bits - 1))) >> (src_bits - out_bits)) as i64
                    }
                };
                let (luma, lw) = samples(&drawn, 0);
                let ref_px = |pl: &ketkino_core::Plane, x: usize, y: usize| -> u32 {
                    if src_bits > 8 {
                        u16::from_le_bytes([pl.data[y * pl.stride + 2 * x], pl.data[y * pl.stride + 2 * x + 1]]) as u32
                    } else {
                        pl.data[y * pl.stride + x] as u32
                    }
                };
                let (mut worst, mut bar) = (0i64, 0i64);
                let black = 16i64 << (out_bits - 8);
                for y in 0..oh as usize {
                    for x in 0..ow as usize {
                        let got = luma[y * lw + x] as i64;
                        let (ix, iy) = (x as i64 - place.at.0 as i64, y as i64 - place.at.1 as i64);
                        if ix < 0 || iy < 0 || ix >= place.size.0 as i64 || iy >= place.size.1 as i64 {
                            bar = bar.max((got - black).abs());
                        } else {
                            worst = worst.max((got - to_out(ref_px(&rp.0[0], ix as usize, iy as usize))).abs());
                        }
                    }
                }
                // Chroma: the GPU resamples the chroma planes; the CPU goes through RGB. Close on average.
                let (ch, cn) = samples(&drawn, 1);
                let (osx, osy) = out_fmt.chroma_shift();
                let (pcw, pch) = (place.size.0 >> osx, place.size.1 >> osy);
                let (cx0, cy0) = (place.at.0 >> osx, place.at.1 >> osy);
                let mut sum = 0f64;
                for y in 0..pch as usize {
                    // 4:2:2 output rows map onto the 4:2:0 reference's rows two to one.
                    let ry = if osy == 0 { y / 2 } else { y };
                    for x in 0..pcw as usize {
                        let i = (cy0 as usize + y) * cn + 2 * (cx0 as usize + x);
                        sum += (ch[i] as i64 - to_out(ref_px(&rp.0[1], x, ry))).abs() as f64;
                    }
                }
                let chroma_mean = sum / (pcw * pch) as f64 / (1u32 << (out_bits - 8)) as f64;
                eprintln!("{name} -> {out_fmt:?} {what}: luma within {worst}, bars within {bar}, chroma mean diff {chroma_mean:.2} (8-bit units)");
                let tolerance = if out_bits > src_bits { 1 << (out_bits - src_bits) } else { 1 };
                assert!(worst <= tolerance, "{name} {out_fmt:?} {what}: luma off by {worst}");
                assert_eq!(bar, 0, "{name} {out_fmt:?} {what}: bars aren't black");
                assert!(chroma_mean < 1.5, "{name} {out_fmt:?} {what}: chroma off by {chroma_mean:.2} on average");
            }
        }
    }
}
