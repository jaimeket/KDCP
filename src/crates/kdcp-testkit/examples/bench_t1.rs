//! Tier-1 micro-benchmark on real code-blocks (single thread):
//! `cargo run --release -p kdcp-testkit --example bench_t1 -- --media <file> [--frames 4] [--res 2k|4k]`.
//!
//! Prints µs per frame for full coding and for early-stop coding at the frame's λ hint, plus a
//! checksum of the produced codewords so optimisations can be checked for identical output.

use std::time::Instant;

use kdcp_core::FrameRate;
use kdcp_image::Crop;
use kdcp_image::colour::{ColourConversion, XyzConverter};
use kdcp_image::fit::{FitMode, FitParams};
use kdcp_image::place::{FrameSettings, process_frame};
use kdcp_j2k::J2kParams;
use kdcp_j2k::native::bench_support::frame_blocks;
use kdcp_j2k::native::t1::encode_block;
use kdcp_media::{KetkinoBackend, MediaBackend, StreamSelection};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let get = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .map(|i| args[i + 1].clone())
    };
    let media = get("--media").expect("--media");
    let frames: usize = get("--frames").map_or(4, |v| v.parse().unwrap());
    let four_k = get("--res").is_some_and(|r| r.eq_ignore_ascii_case("4k"));
    let container = if four_k { (4096, 1716) } else { (2048, 858) };
    let params = if four_k {
        J2kParams::cinema_4k(250, FrameRate::FPS_24)
    } else {
        J2kParams::cinema_2k(150, FrameRate::FPS_24)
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
    let settings = FrameSettings {
        crop: Crop::default(),
        fit: FitParams::new((0, 0), container, FitMode::Fill),
    };
    let conv = XyzConverter::new(&ColourConversion::REC709);
    let mut all = Vec::new();
    for f in 0..frames {
        src.seek(dur * (0.1 + 0.8 * f as f64 / frames as f64))
            .unwrap();
        let rgb = src.next_video().unwrap().unwrap().image;
        let xyz = process_frame(&rgb, &settings, &conv).unwrap();
        all.push(frame_blocks(&xyz, &params));
    }
    let nblocks: usize = all.iter().map(Vec::len).sum();

    // A fixed early-stop λ typical for 2K/150 (see GPUa.md stats): 30.
    for (label, cut) in [
        ("full", None),
        ("early-stop λ=30×0.5", Some(15.0)),
        ("cut 30", Some(30.0)),
        ("cut 60", Some(60.0)),
    ] {
        let t = Instant::now();
        let mut checksum = 0u64;
        let mut bytes = 0usize;
        for blocks in &all {
            for b in blocks {
                let c = encode_block(
                    &b.values,
                    b.w,
                    b.h,
                    b.orient,
                    cut.map(|c: f64| c / b.weight),
                );
                bytes += c.data.len();
                for (i, &x) in c.data.iter().enumerate().step_by(7) {
                    checksum = checksum.wrapping_mul(31).wrapping_add(x as u64 ^ i as u64);
                }
            }
        }
        let us = t.elapsed().as_secs_f64() * 1e6 / frames as f64;
        println!(
            "{label:>22}: {us:>9.0} µs/frame (1 core), {nblocks} blocks, {} KB/frame, checksum {checksum:016x}",
            bytes / 1024 / frames
        );
    }
}
