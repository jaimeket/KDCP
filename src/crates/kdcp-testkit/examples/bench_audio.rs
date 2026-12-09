//! Audio decode check: reads `--seconds` of a file's audio from `--at`, the way the pipeline's
//! sound pass does (one seek, then in order), and reports the time taken, the audio's length
//! against what was asked for, and (with `--ref`) how far the samples are from a reference
//! decode (interleaved f32le at the same rate, e.g. from ffmpeg).
//!
//! ```text
//! cargo run --release -p kdcp-testkit --example bench_audio -- --media <file> [--at 180]
//!     [--seconds 30] [--ref ref.f32] [--dump ours.f32]
//! ```

use std::time::Instant;

use kdcp_media::{KetkinoBackend, MediaBackend, StreamSelection};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let get = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .map(|i| args[i + 1].clone())
    };
    let media = get("--media").expect("--media");
    let at: f64 = get("--at").map_or(180.0, |v| v.parse().unwrap());
    let seconds: f64 = get("--seconds").map_or(30.0, |v| v.parse().unwrap());

    let t0 = Instant::now();
    let mut src = KetkinoBackend
        .open(
            media.as_ref(),
            StreamSelection {
                video: false,
                audio: Some(0),
            },
        )
        .unwrap();
    src.seek(at).unwrap();
    let t_seek = t0.elapsed();
    let mut samples: Vec<f32> = Vec::new();
    let (mut rate, mut channels, mut first_time, mut blocks) = (0, 0, None, 0);
    while let Some(b) = src.next_audio().unwrap() {
        rate = b.sample_rate;
        channels = b.channels as usize;
        first_time.get_or_insert(b.time_seconds);
        blocks += 1;
        samples.extend_from_slice(&b.samples);
        if samples.len() as f64 / (rate as f64 * channels as f64) >= seconds {
            break;
        }
    }
    let t_total = t0.elapsed();
    let got = samples.len() as f64 / (rate as f64 * channels.max(1) as f64);
    println!(
        "seek {:.0} ms, total {:.0} ms; {blocks} blocks, {got:.3} s of audio from t={:.3} ({rate} Hz, {channels} ch)",
        t_seek.as_secs_f64() * 1e3,
        t_total.as_secs_f64() * 1e3,
        first_time.unwrap_or(f64::NAN)
    );
    if let Some(d) = get("--dump") {
        let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(d, bytes).unwrap();
    }
    if let Some(r) = get("--ref") {
        let bytes = std::fs::read(r).unwrap();
        let reference: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let n = reference.len().min(samples.len());
        // Best alignment within ±2 MP3 frames, by sum of squared differences.
        let mut best = (f64::INFINITY, 0isize);
        for lag in (-2304isize..=2304).step_by(channels.max(1)) {
            let mut e = 0.0f64;
            let mut m = 0usize;
            for i in (0..n).step_by(97) {
                let j = i as isize + lag;
                if j >= 0 && (j as usize) < samples.len() {
                    let d = (samples[j as usize] - reference[i]) as f64;
                    e += d * d;
                    m += 1;
                }
            }
            let e = e / m.max(1) as f64;
            if e < best.0 {
                best = (e, lag);
            }
        }
        let lag = best.1;
        let (mut err, mut sig, mut bad) = (0.0f64, 0.0f64, 0usize);
        for (i, &r) in reference.iter().enumerate().take(n) {
            let j = i as isize + lag;
            if j < 0 || j as usize >= samples.len() {
                continue;
            }
            let d = (samples[j as usize] - r) as f64;
            err += d * d;
            sig += (r as f64).powi(2);
            bad += usize::from(d.abs() > 0.01);
        }
        println!(
            "vs reference: lag {} samples/ch, SNR {:.1} dB, {:.3}% of samples off by > 0.01",
            lag / channels.max(1) as isize,
            10.0 * (sig / err.max(1e-30)).log10(),
            100.0 * bad as f64 / n as f64
        );
    }
}
