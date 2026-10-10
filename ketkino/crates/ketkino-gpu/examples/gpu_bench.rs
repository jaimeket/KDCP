//! `cargo run --release -p ketkino-gpu --example gpu_bench`: GPU against CPU conversion on 4K frames.

use ketkino_core::{ColourInfo, PixelFormat, VideoFrame};
use ketkino_gpu::GpuConverter;
use ketkino_scale::{ConvertOptions, convert};
use std::time::Instant;

fn time(label: &str, mut f: impl FnMut()) {
    f();
    let n = 20;
    let t = Instant::now();
    for _ in 0..n {
        f();
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!("{label:44} {ms:7.2} ms  {:6.1} fps", 1000.0 / ms);
}

fn main() {
    let gpu = GpuConverter::new().expect("a GPU");
    println!("GPU: {}", gpu.adapter_name);
    for (fmt, name) in [(PixelFormat::Yuv420p8, "4:2:0 8-bit"), (PixelFormat::Nv12, "NV12"), (PixelFormat::P010, "P010")] {
        let mut f = VideoFrame::alloc(3840, 2160, fmt, ColourInfo::BT709_LIMITED);
        if let ketkino_core::FrameData::Cpu(p) = &mut f.data {
            for pl in &mut p.0 {
                pl.data.iter_mut().enumerate().for_each(|(i, b)| *b = (i * 31 % 251) as u8);
            }
        }
        for (out, oname) in [(PixelFormat::Rgb48, "RGB48"), (PixelFormat::Rgba8, "RGBA8")] {
            let o = ConvertOptions { format: out, ..Default::default() };
            time(&format!("2160p {name} -> {oname}  CPU"), || {
                std::hint::black_box(convert(&f, &o).unwrap());
            });
            time(&format!("2160p {name} -> {oname}  GPU (upload+readback)"), || {
                std::hint::black_box(gpu.convert(&f, &o).unwrap());
            });
        }
    }
}
