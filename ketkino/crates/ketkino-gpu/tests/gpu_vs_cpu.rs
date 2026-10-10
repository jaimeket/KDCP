//! The GPU conversion against the CPU reference: every sample within one code value.

use ketkino_core::{ColourInfo, ColourMatrix, ColourRange, FrameData, PixelFormat, VideoFrame};
use ketkino_gpu::GpuConverter;
use ketkino_scale::{ChromaSiting, ConvertOptions, convert};

/// A frame full of pseudo-random samples valid for its format.
fn noise(format: PixelFormat, w: u32, h: u32, colour: ColourInfo) -> VideoFrame {
    let mut f = VideoFrame::alloc(w, h, format, colour);
    let mut seed = 0x1234_5678u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let (depth, shift) = (format.bit_depth() as u32, if matches!(format, PixelFormat::P010 | PixelFormat::P210) { 6 } else { 0 });
    let wide = format.bytes_per_sample() == 2;
    let FrameData::Cpu(planes) = &mut f.data else { unreachable!() };
    for p in &mut planes.0 {
        if wide {
            for c in p.data.as_chunks_mut::<2>().0 {
                let v = ((next() >> 8) & ((1 << depth) - 1)) as u16;
                *c = (v << shift).to_le_bytes();
            }
        } else {
            p.data.iter_mut().for_each(|b| *b = (next() >> 8) as u8);
        }
    }
    f
}

fn max_diff(a: &VideoFrame, b: &VideoFrame) -> u32 {
    let (a, b) = (a.write_raw_vec(), b.write_raw_vec());
    assert_eq!(a.len(), b.len());
    if a.len() % 2 == 0 && a.len() / (b.len().max(1) / b.len().max(1)) > 0 {
        // Compared as bytes by the caller when 8-bit.
    }
    a.iter().zip(&b).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs()).max().unwrap_or(0)
}

fn diff16(a: &VideoFrame, b: &VideoFrame) -> u32 {
    let (a, b) = (a.write_raw_vec(), b.write_raw_vec());
    assert_eq!(a.len(), b.len());
    a.as_chunks::<2>()
        .0
        .iter()
        .zip(b.as_chunks::<2>().0)
        .map(|(x, y)| (u16::from_le_bytes(*x) as i32 - u16::from_le_bytes(*y) as i32).unsigned_abs())
        .max()
        .unwrap_or(0)
}

#[test]
fn gpu_matches_cpu_on_every_layout() {
    let Some(gpu) = GpuConverter::new() else {
        eprintln!("SKIPPED: no GPU adapter");
        return;
    };
    eprintln!("GPU: {}", gpu.adapter_name);
    let formats = [
        PixelFormat::Yuv420p8,
        PixelFormat::Yuv422p8,
        PixelFormat::Yuv444p8,
        PixelFormat::Yuv420p10,
        PixelFormat::Yuv422p10,
        PixelFormat::Yuv444p12,
        PixelFormat::Nv12,
        PixelFormat::P010,
        PixelFormat::Nv16,
        PixelFormat::P210,
        PixelFormat::Gray8,
        PixelFormat::Gray16,
    ];
    let colours = [
        ColourInfo::BT709_LIMITED,
        ColourInfo { matrix: ColourMatrix::Bt601, range: ColourRange::Full, ..ColourInfo::BT709_LIMITED },
        ColourInfo { matrix: ColourMatrix::Bt2020Ncl, ..ColourInfo::BT709_LIMITED },
        ColourInfo { matrix: ColourMatrix::Identity, range: ColourRange::Full, ..ColourInfo::BT709_LIMITED },
    ];
    let mut worst = 0;
    for format in formats {
        for (ci, colour) in colours.iter().enumerate() {
            if ci == 3 && format.chroma_shift() != (0, 0) {
                continue; // identity needs full-resolution planes
            }
            // Odd sizes exercise the chroma edges and the odd-width pair.
            for (w, h) in [(64, 48), (37, 23), (1, 1), (2, 3)] {
                let f = noise(format, w, h, *colour);
                for siting in [ChromaSiting::Left, ChromaSiting::Centre] {
                    for (out, tol) in [(PixelFormat::Rgb48, 1), (PixelFormat::Rgba64, 1), (PixelFormat::Rgba8, 1)] {
                        let opts = ConvertOptions { format: out, siting, ..Default::default() };
                        let cpu = convert(&f, &opts).unwrap();
                        let g = gpu.convert(&f, &opts).unwrap();
                        let d = if out == PixelFormat::Rgba8 { max_diff(&cpu, &g) } else { diff16(&cpu, &g) };
                        worst = worst.max(d);
                        assert!(d <= tol, "{format:?} {w}x{h} colour {ci} {siting:?} -> {out:?}: GPU differs from CPU by {d}");
                    }
                }
            }
        }
    }
    eprintln!("worst GPU/CPU difference over all cases: {worst} code value(s)");
}

#[test]
fn gpu_scaling_matches_cpu() {
    use ketkino_scale::Filter;
    let Some(gpu) = GpuConverter::new() else {
        eprintln!("SKIPPED: no GPU adapter");
        return;
    };
    let mut worst = 0;
    for format in [PixelFormat::Yuv420p8, PixelFormat::Yuv422p10, PixelFormat::Yuv444p8, PixelFormat::Nv12, PixelFormat::P010, PixelFormat::Gray8] {
        let f = noise(format, 96, 54, ColourInfo::BT709_LIMITED);
        for filter in [Filter::Nearest, Filter::Bilinear, Filter::Bicubic, Filter::Lanczos3, Filter::Area] {
            for size in [(48, 27), (37, 19), (200, 101), (1, 1)] {
                for out in [PixelFormat::Rgb48, PixelFormat::Rgba8] {
                    let opts = ConvertOptions { format: out, size: Some(size), filter, ..Default::default() };
                    let cpu = convert(&f, &opts).unwrap();
                    let g = gpu.convert(&f, &opts).unwrap();
                    assert_eq!((g.width, g.height), size);
                    let d = if out == PixelFormat::Rgba8 { max_diff(&cpu, &g) } else { diff16(&cpu, &g) };
                    worst = worst.max(d);
                    assert!(d <= 1, "{format:?} {filter:?} -> {size:?} {out:?}: GPU differs from CPU by {d}");
                }
            }
        }
    }
    eprintln!("scaling: worst GPU/CPU difference {worst} code value(s)");
}

#[test]
fn gpu_crop_matches_cpu() {
    use ketkino_scale::Filter;
    let Some(gpu) = GpuConverter::new() else {
        eprintln!("SKIPPED: no GPU adapter");
        return;
    };
    let mut worst = 0;
    for format in [PixelFormat::Yuv420p8, PixelFormat::Yuv422p10, PixelFormat::Nv12, PixelFormat::P010, PixelFormat::Yuv444p8] {
        let f = noise(format, 96, 54, ColourInfo::BT709_LIMITED);
        for crop in [(0, 0, 96, 54), (16, 8, 64, 36), (13, 7, 50, 31), (90, 50, 20, 20)] {
            for size in [None, Some((40, 22)), Some((130, 70))] {
                let opts = ConvertOptions { crop: Some(crop), size, filter: Filter::Bicubic, ..Default::default() };
                let (cpu, g) = (convert(&f, &opts).unwrap(), gpu.convert(&f, &opts).unwrap());
                assert_eq!((cpu.width, cpu.height), (g.width, g.height), "{format:?} {crop:?} {size:?}");
                let d = diff16(&cpu, &g);
                worst = worst.max(d);
                assert!(d <= 1, "{format:?} crop {crop:?} size {size:?}: GPU differs from CPU by {d}");
            }
        }
    }
    eprintln!("crop: worst GPU/CPU difference {worst} code value(s)");
}
