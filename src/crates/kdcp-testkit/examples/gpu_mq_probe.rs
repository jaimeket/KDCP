//! R3.3 probe (GPUa.md): how fast can the GPU run the MQ coder, the serial core of Tier-1?
//!
//! ```text
//! cargo run --release -p kdcp-testkit --features mq-trace --example gpu_mq_probe -- \
//!     --media <file> [--frames 4] [--res 2k|4k]
//! ```
//!
//! Records every block's MQ symbols while coding real frames on the CPU, then times the MQ coder
//! alone over those symbols: on the CPU (1 thread, all threads) and on the GPU (one lane per
//! block, and one SIMD group per block as a cooperative kernel would use). Outputs are checked
//! byte for byte against the CPU Tier-1.

use std::time::Instant;

use kdcp_core::FrameRate;
use kdcp_image::Crop;
use kdcp_image::colour::{ColourConversion, XyzConverter};
use kdcp_image::fit::{FitMode, FitParams};
use kdcp_image::place::{FrameSettings, process_frame};
use kdcp_j2k::J2kParams;
use kdcp_j2k::gpu::probe::{Layout, mq_probe};
use kdcp_j2k::native::bench_support::frame_blocks;
use kdcp_j2k::native::mq::{MqEncoder, trace};
use kdcp_j2k::native::t1::encode_block;
use kdcp_media::{KetkinoBackend, MediaBackend, StreamSelection};
use rayon::prelude::*;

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
    let mut blocks = Vec::new();
    for f in 0..frames {
        src.seek(dur * (0.1 + 0.8 * f as f64 / frames as f64))
            .unwrap();
        let rgb = src.next_video().unwrap().unwrap().image;
        let xyz = process_frame(&rgb, &settings, &conv).unwrap();
        blocks.extend(frame_blocks(&xyz, &params));
    }
    let per_frame = |d: std::time::Duration| d.as_secs_f64() * 1e3 / frames as f64;

    // Full coding, and the early stop typical of 2K/150 (λ 30 × 0.5, as bench_t1).
    for (label, cut) in [("full", None), ("early stop", Some(15.0))] {
        trace::take();
        let t = Instant::now();
        let mut streams = Vec::with_capacity(blocks.len());
        let mut codes = Vec::with_capacity(blocks.len());
        for b in &blocks {
            let c = encode_block(
                &b.values,
                b.w,
                b.h,
                b.orient,
                cut.map(|c: f64| c / b.weight),
            );
            streams.push(trace::take());
            codes.push(c.data);
        }
        let t1 = t.elapsed();
        let symbols: usize = streams.iter().map(Vec::len).sum();

        let replay = |s: &Vec<u16>| {
            trace::enable(false);
            let mut mq = MqEncoder::new();
            for &x in s {
                mq.encode((x >> 1) as usize, (x & 1) as u8);
            }
            mq.flush()
        };
        // Blocks with no symbols have no codeword in the CPU output.
        let same = |out: &[Vec<u8>]| {
            out.iter()
                .zip(&codes)
                .zip(&streams)
                .filter(|((o, c), s)| !s.is_empty() && o != c)
                .count()
        };
        let cpu: Vec<Vec<u8>> = streams.iter().map(replay).collect();
        // Tier-1 without tracing, for the split of its time between modelling and MQ.
        let t = Instant::now();
        for b in &blocks {
            std::hint::black_box(encode_block(
                &b.values,
                b.w,
                b.h,
                b.orient,
                cut.map(|c: f64| c / b.weight),
            ));
        }
        let t1_clean = t.elapsed();
        // What a CPU-side rate estimate would cost if MQ moved to the GPU: the context state
        // machine plus a cost table, no A/C registers or bytes.
        let t = Instant::now();
        let bits: f64 = streams.iter().map(|s| estimate_bits(s)).sum();
        std::hint::black_box(bits);
        let est = t.elapsed();
        let t = Instant::now();
        for s in &streams {
            std::hint::black_box(replay(s));
        }
        let cpu1 = t.elapsed();
        let t = Instant::now();
        streams.par_iter().for_each(|s| {
            std::hint::black_box(replay(s));
        });
        let cpun = t.elapsed();
        println!(
            "{label}: {} blocks/frame, {:.2} M symbols/frame; CPU Tier-1 {:.1} ms/frame (1 thread; {:.1} with tracing)",
            blocks.len() / frames,
            symbols as f64 / 1e6 / frames as f64,
            per_frame(t1_clean),
            per_frame(t1)
        );
        println!(
            "  CPU rate estimate only (context states + cost table): 1 thread {:.1} ms/frame",
            per_frame(est)
        );
        println!(
            "  CPU MQ only: 1 thread {:.1} ms/frame, all threads {:.1} ms/frame ({} mismatches)",
            per_frame(cpu1),
            per_frame(cpun),
            same(&cpu)
        );
        for layout in [Layout::LanePerBlock, Layout::GroupPerBlock] {
            let (gpu, t) = mq_probe(&streams, layout, 5);
            println!(
                "  GPU MQ only, {layout:?}: {:.1} ms/frame ({} mismatches)",
                per_frame(t),
                same(&gpu)
            );
        }
        // Interference: the GPU coding (lane per block, many rounds) while every CPU core runs
        // Tier-1, against Tier-1 alone.
        let cpu_load = || {
            let t = Instant::now();
            for _ in 0..3 {
                blocks.par_iter().for_each(|b| {
                    std::hint::black_box(encode_block(
                        &b.values,
                        b.w,
                        b.h,
                        b.orient,
                        cut.map(|c: f64| c / b.weight),
                    ));
                });
            }
            t.elapsed() / 3
        };
        trace::enable(false);
        let alone = cpu_load();
        let (with_gpu, gpu_t) = std::thread::scope(|sc| {
            let g = sc.spawn(|| mq_probe(&streams, Layout::LanePerBlock, 40).1);
            std::thread::sleep(std::time::Duration::from_millis(300));
            let c = cpu_load();
            (c, g.join().unwrap())
        });
        trace::enable(true);
        println!(
            "  CPU Tier-1 all threads: alone {:.1} ms/frame, with the GPU busy {:.1} ms/frame (GPU best {:.1} ms/frame meanwhile)",
            per_frame(alone),
            per_frame(with_gpu),
            per_frame(gpu_t)
        );
    }
}

/// Roughly the bits the MQ coder would spend on these symbols, from the context states alone
/// (−log₂ of the coded symbol's probability, with Qe / 0x8000 for the LPS probability). Only its
/// cost is measured: the size it gives is not calibrated.
fn estimate_bits(s: &[u16]) -> f64 {
    const QE: [u16; 47] = [
        0x5601, 0x3401, 0x1801, 0x0AC1, 0x0521, 0x0221, 0x5601, 0x5401, 0x4801, 0x3801, 0x3001,
        0x2401, 0x1C01, 0x1601, 0x5601, 0x5401, 0x5101, 0x4801, 0x3801, 0x3401, 0x3001, 0x2801,
        0x2401, 0x2201, 0x1C01, 0x1801, 0x1601, 0x1401, 0x1201, 0x1101, 0x0AC1, 0x09C1, 0x08A1,
        0x0521, 0x0441, 0x02A1, 0x0221, 0x0141, 0x0111, 0x0085, 0x0049, 0x0025, 0x0015, 0x0009,
        0x0005, 0x0001, 0x5601,
    ];
    const NMPS: [u8; 47] = [
        1, 2, 3, 4, 5, 38, 7, 8, 9, 10, 11, 12, 13, 29, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
        26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 45, 46,
    ];
    const NLPS: [u8; 47] = [
        1, 6, 9, 12, 29, 33, 6, 14, 14, 14, 17, 18, 20, 21, 14, 14, 15, 16, 17, 18, 19, 19, 20, 21,
        22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 46,
    ];
    // Cost in 1/256 bit of coding the MPS / LPS in each state.
    static COST: std::sync::OnceLock<[[u32; 2]; 47]> = std::sync::OnceLock::new();
    let cost = COST.get_or_init(|| {
        let mut c = [[0u32; 2]; 47];
        for (i, q) in QE.iter().enumerate() {
            let p = (*q as f64 / 0x8000 as f64).min(0.5);
            c[i] = [
                (-(1.0 - p).log2() * 256.0) as u32,
                (-p.log2() * 256.0) as u32,
            ];
        }
        c
    });
    let mut index = [0u8; 19];
    let mut mps = [0u8; 19];
    index[18] = 46;
    index[17] = 3;
    index[0] = 4;
    let mut total = 0u32;
    for &x in s {
        let (cx, d) = ((x >> 1) as usize % 19, (x & 1) as u8);
        let i = index[cx] as usize % 47;
        if d == mps[cx] {
            total += cost[i][0];
            index[cx] = NMPS[i];
        } else {
            total += cost[i][1];
            if QE[i] == 0x5601 && (i == 0 || i == 6 || i == 14) {
                mps[cx] ^= 1;
            }
            index[cx] = NLPS[i];
        }
    }
    total as f64 / 256.0
}
