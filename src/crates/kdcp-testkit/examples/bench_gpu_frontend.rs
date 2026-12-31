//! The GPU front end against the CPU's on real frames (plan Phase 14, M2).
//!
//! ```text
//! cargo run --release -p kdcp-testkit --example bench_gpu_frontend -- \
//!     --media <file> [--frames 8] [--res 2k|4k] [--quality standard|maximum] [--loop 200]
//! ```
//!
//! Reports coefficient differences, the PSNR and size of both encodes, and the GPU's time per
//! frame alone and with three frames in flight. `--loop N` only runs N frames through the GPU:
//! its CPU cost is the user + sys time of `/usr/bin/time` for two values of N.

use std::collections::VecDeque;
use std::time::Instant;

use kdcp_core::FrameRate;
use kdcp_image::colour::{ColourConversion, XyzConverter};
use kdcp_image::fit::{FitMode, FitParams};
use kdcp_image::place::{FrameSettings, process_frame};
use kdcp_image::{Crop, Xyz12Image};
use kdcp_j2k::gpu::frontend::GpuFrontend;
use kdcp_j2k::native::{NativeEncoder, Planes};
use kdcp_j2k::{J2kDecoder, J2kParams, OpenJpeg, Quality};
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
    let (container, mut params) = if four_k {
        ((4096, 1716), J2kParams::cinema_4k(250, FrameRate::FPS_24))
    } else {
        ((2048, 858), J2kParams::cinema_2k(150, FrameRate::FPS_24))
    };
    params.quality = match get("--quality").as_deref() {
        Some("maximum") => Quality::Maximum,
        _ => Quality::Standard,
    };
    let select = StreamSelection {
        video: true,
        audio: None,
    };
    let mut src = KetkinoBackend.open(media.as_ref(), select).unwrap();
    let duration = src.info().duration_seconds.unwrap_or(600.0);
    // Two shots, so that one odd frame doesn't decide.
    let mut raw = Vec::new();
    for spot in [0.3, 0.6] {
        src.seek(duration * spot).unwrap();
        raw.extend((0..frames.div_ceil(2)).map(|_| src.next_video().unwrap().unwrap().image));
    }
    let settings = FrameSettings {
        crop: Crop::default(),
        fit: FitParams::new((0, 0), container, FitMode::Fill),
    };
    let converter = XyzConverter::new(&ColourConversion::REC709);
    let gpu = GpuFrontend::new().expect("a GPU with shared memory");
    let size = (raw[0].width(), raw[0].height());
    let setup = gpu.setup(size, &settings, &converter, &params).unwrap();
    println!(
        "{}: {}×{} → {}×{}",
        gpu.adapter_name, size.0, size.1, container.0, container.1
    );

    let in_flight = |n: usize| {
        let mut queue = VecDeque::new();
        for i in 0..n {
            queue.push_back(setup.submit(&raw[i % raw.len()]).unwrap());
            if queue.len() == 3 {
                queue.pop_front().unwrap().finish().unwrap();
            }
        }
        for p in queue {
            p.finish().unwrap();
        }
    };
    if let Some(n) = get("--loop") {
        in_flight(n.parse().unwrap());
        return;
    }

    let (cpu, ours) = (NativeEncoder::new(), NativeEncoder::new());
    let (mut different, mut total, mut largest) = (0u64, 0u64, 0f32);
    let (mut worst_psnr, mut sums) = (0f64, [0f64; 4]);
    for img in &raw {
        let xyz = process_frame(img, &settings, &converter).unwrap();
        let a = Planes::new(&xyz, &params).unwrap().quantise(&params);
        let b = setup.submit(img).unwrap().finish().unwrap();
        for c in 0..3 {
            for (x, y) in a.plane(c).iter().zip(b.plane(c)) {
                total += 1;
                different += u64::from(x.trunc() != y.trunc());
                largest = largest.max((x - y).abs());
            }
        }
        let streams = [
            cpu.encode_planes(&a, &params).unwrap(),
            ours.encode_planes(&b, &params).unwrap(),
        ];
        let p = [&streams[0], &streams[1]].map(|s| psnr(&xyz, &OpenJpeg.decode(s, 0).unwrap()));
        worst_psnr = worst_psnr.min(p[1] - p[0]);
        for (s, v) in
            sums.iter_mut()
                .zip([p[0], p[1], streams[0].len() as f64, streams[1].len() as f64])
        {
            *s += v / raw.len() as f64;
        }
    }
    println!(
        "coefficients: {different} of {total} differ after truncation ({:.4}%), largest \
         difference {largest:.4} steps",
        100.0 * different as f64 / total as f64
    );
    println!(
        "PSNR: CPU {:.3} dB, GPU {:.3} dB (mean {:+.4}, worst {worst_psnr:+.4}); size {:+.3}%",
        sums[0],
        sums[1],
        sums[1] - sums[0],
        100.0 * (sums[3] / sums[2] - 1.0)
    );

    in_flight(6); // warm up
    let (mut submit, mut wait) = (0.0, 0.0);
    let n = 30;
    for i in 0..n {
        let t = Instant::now();
        let p = setup.submit(&raw[i % raw.len()]).unwrap();
        submit += t.elapsed().as_secs_f64() * 1e3 / n as f64;
        let t = Instant::now();
        p.finish().unwrap();
        wait += t.elapsed().as_secs_f64() * 1e3 / n as f64;
    }
    let t = Instant::now();
    in_flight(90);
    println!(
        "one at a time: submit {submit:.2} ms (with the upload), wait {wait:.2} ms; three in \
         flight: {:.2} ms per frame",
        t.elapsed().as_secs_f64() * 1e3 / 90.0
    );
}

fn psnr(a: &Xyz12Image, b: &Xyz12Image) -> f64 {
    let sum: f64 = a
        .data()
        .iter()
        .zip(b.data())
        .map(|(x, y)| (*x as f64 - *y as f64).powi(2))
        .sum();
    10.0 * (4095f64.powi(2) / (sum / a.data().len() as f64)).log10()
}
