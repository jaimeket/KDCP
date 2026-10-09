//! RGB → X'Y'Z' conversion speed on one 2K Flat frame:
//! `cargo run --release -p kdcp-image --example bench_xyz`.
use kdcp_image::RgbF32Image;
use kdcp_image::colour::{ColourConversion, XyzConverter};

fn main() {
    let (w, h) = (1998u32, 1080u32);
    let mut img = RgbF32Image::new(w, h);
    for (i, v) in img.data_mut().iter_mut().enumerate() {
        *v = ((i * 7919) % 65536) as f32 / 65535.0;
    }
    let conv = XyzConverter::new(&ColourConversion::REC709);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    pool.install(|| {
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let out = conv.convert_f32(&img);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            println!(
                "{ms:.1} ms/frame (1 thread), checksum {}",
                out.data().iter().map(|&v| v as u64).sum::<u64>()
            );
        }
    });
}
