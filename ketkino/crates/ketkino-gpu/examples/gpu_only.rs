//! GPU throughput alone: one hardware-decoded frame converted over and over (no decoding).
//! `cargo run --release -p ketkino-gpu --example gpu_only -- <file>`

use ketkino_codec::{DecoderOptions, Frame, HwPolicy, StreamReader};
use ketkino_core::{FileSource, PixelFormat, StreamKind};
use ketkino_gpu::GpuConverter;
use ketkino_scale::{ConvertOptions, Filter};
use std::sync::Arc;
use std::time::Instant;

fn main() {
    let path = std::env::args().nth(1).expect("file");
    let gpu = GpuConverter::new().expect("GPU");
    let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
    let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
    let mut r = StreamReader::with_options(demux, v, DecoderOptions { hw: HwPolicy::Required, gpu_surfaces: true }).unwrap();
    let Some(Frame::Video(f)) = r.next_frame().unwrap() else { panic!("no frame") };
    let (w, h) = (f.width, f.height);
    // Width `x` with the source's aspect ratio (even height).
    let half = |x: u32, _: u32| (x, (x as f64 * h as f64 / w as f64 / 2.0).round() as u32 * 2);
    let cases = [
        ("RGB48 full size", ConvertOptions::default()),
        ("RGBA8 full size", ConvertOptions { format: PixelFormat::Rgba8, ..Default::default() }),
        ("RGB48 2048 Lanczos", ConvertOptions { size: Some(half(2048, 0)), filter: Filter::Lanczos3, ..Default::default() }),
        ("RGB48 2048 bicubic", ConvertOptions { size: Some(half(2048, 0)), filter: Filter::Bicubic, ..Default::default() }),
        ("RGBA8 960 bilinear", ConvertOptions { format: PixelFormat::Rgba8, size: Some(half(960, 0)), filter: Filter::Bilinear, ..Default::default() }),
    ];
    for (label, o) in cases {
        let n = 200;
        // To a texture (no readback) and to CPU memory (pipelined readback).
        if o.format == PixelFormat::Rgba8 {
            let _ = gpu.convert_to_texture(&f, &o).unwrap();
            gpu.wait().unwrap();
            let t = Instant::now();
            for i in 0..n {
                std::hint::black_box(gpu.convert_to_texture(&f, &o).unwrap());
                if i % 4 == 3 {
                    gpu.wait().unwrap();
                }
            }
            gpu.wait().unwrap();
            let ms = t.elapsed().as_secs_f64() * 1e3 / n as f64;
            println!("{w}x{h} -> {label:22} texture    {ms:6.2} ms  {:6.0} fps", 1000.0 / ms);
        }
        let t = Instant::now();
        let mut q = std::collections::VecDeque::new();
        for _ in 0..n {
            q.push_back(gpu.submit(&f, &o).unwrap());
            if q.len() > 3 {
                std::hint::black_box(gpu.finish(q.pop_front().unwrap()).unwrap());
            }
        }
        for p in q {
            std::hint::black_box(gpu.finish(p).unwrap());
        }
        let ms = t.elapsed().as_secs_f64() * 1e3 / n as f64;
        println!("{w}x{h} -> {label:22} CPU memory {ms:6.2} ms  {:6.0} fps", 1000.0 / ms);
    }
}
