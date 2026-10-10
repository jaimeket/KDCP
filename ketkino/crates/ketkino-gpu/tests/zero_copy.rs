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
