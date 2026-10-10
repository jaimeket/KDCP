//! `cargo run --release -p ketkino-scale --example scale_bench`: conversion speed on 4K frames.

use ketkino_core::{ColourInfo, PixelFormat, VideoFrame};
use ketkino_scale::{ConvertOptions, Filter, convert};
use std::time::Instant;

fn time(label: &str, f: &VideoFrame, opts: &ConvertOptions) {
    let _ = convert(f, opts).unwrap();
    let n = 10;
    let t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(convert(f, opts).unwrap());
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!("{label:48} {ms:7.2} ms  {:6.1} fps", 1000.0 / ms);
}

fn main() {
    let c = ColourInfo::BT709_LIMITED;
    for (fmt, name) in [(PixelFormat::Yuv420p8, "4:2:0 8-bit"), (PixelFormat::Yuv422p10, "4:2:2 10-bit")] {
        let mut f = VideoFrame::alloc(3840, 2160, fmt, c);
        if let ketkino_core::FrameData::Cpu(p) = &mut f.data {
            for pl in &mut p.0 {
                pl.data.iter_mut().enumerate().for_each(|(i, b)| *b = (i * 31 % 251) as u8);
            }
        }
        let rgb = |size, filter| ConvertOptions { size, filter, ..Default::default() };
        time(&format!("2160p {name} -> RGB48"), &f, &rgb(None, Filter::Bicubic));
        time(&format!("2160p {name} -> RGB48 2048x1080 bicubic"), &f, &rgb(Some((2048, 1080)), Filter::Bicubic));
        time(&format!("2160p {name} -> RGB48 960x540 area"), &f, &rgb(Some((960, 540)), Filter::Area));
        time(&format!("2160p {name} -> RGB48 960x540 bilinear"), &f, &rgb(Some((960, 540)), Filter::Bilinear));
        time(&format!("2160p {name} -> RGBA8"), &f, &ConvertOptions { format: PixelFormat::Rgba8, ..Default::default() });
    }
}
