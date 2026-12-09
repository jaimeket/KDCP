//! Front-end micro-benchmark (round 3, R3.2): times each stage of the per-frame chain on one
//! thread, the way a pipeline worker runs it.
//!
//! ```text
//! RAYON_NUM_THREADS=1 cargo run --release -p kdcp-testkit --example bench_frontend -- \
//!     --media <file> [--frames 8] [--res 2k|4k] [--quality standard|maximum]
//! ```
//!
//! Stages: crop + `to_f32`, resize (Lanczos3), place into the container, colour conversion to
//! 12-bit X'Y'Z', then the encoder (its own breakdown comes from `KDCP_J2K_PROFILE=1`).

use std::time::{Duration, Instant};

use kdcp_core::FrameRate;
use kdcp_image::Crop;
use kdcp_image::colour::{ColourConversion, XyzConverter};
use kdcp_image::fit::{FitMode, FitParams, compute_placement};
use kdcp_image::place::place;
use kdcp_image::resize::resize;
use kdcp_j2k::{J2kEncoder, J2kParams, Quality};
use kdcp_media::{KetkinoBackend, MediaBackend, StreamSelection};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let get = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .map(|i| args[i + 1].clone())
    };
    let media = get("--media").expect("--media");
    let frames: usize = get("--frames").map_or(8, |v| v.parse().unwrap());
    let four_k = get("--res").is_some_and(|r| r.eq_ignore_ascii_case("4k"));
    let container = if four_k { (4096, 1716) } else { (2048, 858) };
    let mut params = if four_k {
        J2kParams::cinema_4k(250, FrameRate::FPS_24)
    } else {
        J2kParams::cinema_2k(150, FrameRate::FPS_24)
    };
    params.quality = match get("--quality").as_deref() {
        Some("maximum") => Quality::Maximum,
        Some("high") => Quality::High,
        _ => Quality::Standard,
    };

    let mut src = KetkinoBackend
        .open(
            media.as_ref(),
            StreamSelection {
                video: true,
                audio: None,
            },
        )
        .unwrap();
    let dur = src.info().duration_seconds.unwrap_or(600.0);
    src.seek(dur * 0.3).unwrap();
    let raw: Vec<_> = (0..frames)
        .map(|_| src.next_video().unwrap().unwrap().image)
        .collect();
    let conv = XyzConverter::new(&ColourConversion::REC709);
    let enc = kdcp_j2k::native::NativeEncoder::new();

    let mut t = [Duration::ZERO; 5];
    let names = ["crop+to_f32", "resize", "place", "colour", "encode"];
    for img in &raw {
        let fit = FitParams {
            source_width: img.width(),
            source_height: img.height(),
            ..FitParams::new((0, 0), container, FitMode::Fill)
        };
        let placement = compute_placement(&fit);
        let s = Instant::now();
        let cropped = img.crop(Crop::default()).unwrap();
        let f = cropped.to_f32();
        t[0] += s.elapsed();
        let s = Instant::now();
        let scaled = resize(&f, placement.scaled_width, placement.scaled_height).unwrap();
        t[1] += s.elapsed();
        let s = Instant::now();
        let rgb = place(&scaled, &placement);
        t[2] += s.elapsed();
        let s = Instant::now();
        let xyz = conv.convert_f32(&rgb);
        t[3] += s.elapsed();
        let s = Instant::now();
        let cs = enc.encode(&xyz, &params).unwrap();
        t[4] += s.elapsed();
        std::hint::black_box(cs);
    }
    let total: Duration = t.iter().sum();
    let src_dim = (raw[0].width(), raw[0].height());
    println!(
        "{}×{} → {}×{}, {frames} frames, ms/frame (threads: {}):",
        src_dim.0,
        src_dim.1,
        container.0,
        container.1,
        rayon::current_num_threads()
    );
    for (n, d) in names.iter().zip(t) {
        let ms = d.as_secs_f64() * 1e3 / frames as f64;
        println!(
            "  {n:>12}: {ms:7.2}  ({:4.1}%)",
            100.0 * d.as_secs_f64() / total.as_secs_f64()
        );
    }
    println!(
        "  {:>12}: {:7.2}",
        "total",
        total.as_secs_f64() * 1e3 / frames as f64
    );
}
