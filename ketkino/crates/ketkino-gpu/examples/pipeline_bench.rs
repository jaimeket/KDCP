//! `cargo run --release -p ketkino-gpu --example pipeline_bench -- <file>`
//!
//! Decode plus conversion to RGB, end to end, against FFmpeg doing the same job.

use ketkino_codec::{DecoderOptions, Frame, HwPolicy, StreamReader};
use ketkino_core::{FileSource, PixelFormat, StreamKind};
use ketkino_gpu::GpuConverter;
use ketkino_scale::{ConvertOptions, convert};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

fn reader(path: &Path, hw: HwPolicy, surfaces: bool) -> StreamReader {
    let demux = ketkino_format::open(Arc::new(FileSource::open(path).unwrap())).unwrap();
    let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
    StreamReader::with_options(demux, v, DecoderOptions { hw, gpu_surfaces: surfaces }).unwrap()
}

/// `KETKINO_BENCH_FRAMES` limits the run (long real files).
fn limit() -> usize {
    std::env::var("KETKINO_BENCH_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX)
}

/// CPU seconds (user + system) used so far by this process, or by finished child processes.
fn cpu_seconds(children: bool) -> f64 {
    let mut u = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    let who = if children { libc::RUSAGE_CHILDREN } else { libc::RUSAGE_SELF };
    // SAFETY: getrusage fills the struct we pass.
    #[allow(unsafe_code)]
    let u = unsafe {
        libc::getrusage(who, u.as_mut_ptr());
        u.assume_init()
    };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(u.ru_utime) + tv(u.ru_stime)
}

thread_local! {
    static CPU0: std::cell::Cell<(f64, f64)> = const { std::cell::Cell::new((0.0, 0.0)) };
}

/// Marks the start of a measurement.
fn start() -> Instant {
    CPU0.with(|c| c.set((cpu_seconds(false), cpu_seconds(true))));
    Instant::now()
}

fn report(label: &str, frames: usize, t: Instant) {
    let s = t.elapsed().as_secs_f64();
    let (a, b) = CPU0.with(|c| c.get());
    let cpu = (cpu_seconds(false) - a) + (cpu_seconds(true) - b);
    println!("{label:66} {frames:4} frames {s:7.3} s {:7.1} fps  CPU {:4.1} cores", frames as f64 / s, cpu / s);
}

fn frames_arg() -> Vec<String> {
    match limit() {
        usize::MAX => Vec::new(),
        n => vec!["-frames:v".into(), n.to_string()],
    }
}

fn ffmpeg(label: &str, args: &[&str], path: &Path, frames: usize) {
    let t = start();
    let ok = Command::new("/opt/homebrew/bin/ffmpeg")
        .args(["-v", "error"])
        .args(&args[..args.len() - 1])
        .arg("-i")
        .arg(path)
        .args(frames_arg())
        .args(args[args.len() - 1].split(' '))
        .status()
        .unwrap()
        .success();
    assert!(ok, "{label}");
    report(label, frames, t);
}

fn main() {
    let path = std::path::PathBuf::from(std::env::args().nth(1).expect("file"));
    let gpu = GpuConverter::new().expect("GPU");
    let rgba = ConvertOptions { format: PixelFormat::Rgba8, ..Default::default() };
    let rgb48 = ConvertOptions::default();

    let only = std::env::args().nth(2);
    let mut r = reader(&path, HwPolicy::Required, true);
    let t = start();
    let mut n = 0;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        std::hint::black_box(f);
        n += 1;
    }
    report("ketkino: hardware decode only (surfaces, no conversion)", n, t);
    if only.as_deref() == Some("decode") {
        ffmpeg("ffmpeg: software decode only", &["-f null -"], &path, n);
        ffmpeg(
            "ffmpeg: VideoToolbox decode only (frames stay on GPU)",
            &["-hwaccel", "videotoolbox", "-hwaccel_output_format", "videotoolbox_vld", "-f null -"],
            &path,
            n,
        );
        return;
    }

    // Ketkino, CPU only.
    let mut r = reader(&path, HwPolicy::Off, false);
    let t = start();
    let mut n = 0;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        std::hint::black_box(convert(&f, &rgba).unwrap());
        n += 1;
    }
    report("ketkino: software decode + CPU convert -> RGBA8", n, t);
    let frames = n;

    let mut r = reader(&path, HwPolicy::Required, false);
    let t = start();
    let mut n = 0;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        std::hint::black_box(convert(&f, &rgba).unwrap());
        n += 1;
    }
    report("ketkino: hardware decode (copy) + CPU convert -> RGBA8", n, t);

    // The display path: nothing comes back to the CPU.
    let mut r = reader(&path, HwPolicy::Required, true);
    let t = start();
    let mut n = 0;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        std::hint::black_box(gpu.convert_to_texture(&f, &rgba).unwrap());
        n += 1;
        if n % 4 == 0 {
            gpu.wait().unwrap(); // a player keeps a few frames in flight, not the whole file
        }
    }
    gpu.wait().unwrap();
    report("ketkino: hardware decode -> zero-copy GPU -> RGBA8 texture", n, t);

    let mut r = reader(&path, HwPolicy::Required, true);
    let t = start();
    let mut n = 0;
    let mut in_flight = std::collections::VecDeque::new();
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        in_flight.push_back(gpu.submit(&f, &rgb48).unwrap());
        if in_flight.len() > 3 {
            std::hint::black_box(gpu.finish(in_flight.pop_front().unwrap()).unwrap());
        }
        n += 1;
    }
    for p in in_flight {
        std::hint::black_box(gpu.finish(p).unwrap());
    }
    report("ketkino: hardware decode -> zero-copy GPU -> RGB48 in CPU memory", n, t);

    let mut r = reader(&path, HwPolicy::Required, false);
    let t = start();
    let mut n = 0;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        std::hint::black_box(convert(&f, &rgb48).unwrap());
        n += 1;
    }
    report("ketkino: hardware decode (copy) + CPU convert -> RGB48", n, t);

    // Scaled: a 2K DCP from a 4K source (Lanczos-3, RGB48) and an editor preview (bilinear, RGBA).
    let (sw, sh) = {
        let r = reader(&path, HwPolicy::Off, false);
        let v = r.stream().video.clone().unwrap();
        (v.width, v.height)
    };
    let dcp = (2048u32, ((2048.0 * sh as f64 / sw as f64 / 2.0).round() as u32) * 2);
    let preview = (960u32, ((960.0 * sh as f64 / sw as f64 / 2.0).round() as u32) * 2);
    let lanczos = ConvertOptions { size: Some(dcp), filter: ketkino_scale::Filter::Lanczos3, ..Default::default() };
    let small = ConvertOptions { format: PixelFormat::Rgba8, size: Some(preview), filter: ketkino_scale::Filter::Bilinear, ..Default::default() };

    let mut r = reader(&path, HwPolicy::Required, true);
    let t = start();
    let mut n = 0;
    let mut in_flight = std::collections::VecDeque::new();
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        in_flight.push_back(gpu.submit(&f, &lanczos).unwrap());
        if in_flight.len() > 3 {
            std::hint::black_box(gpu.finish(in_flight.pop_front().unwrap()).unwrap());
        }
        n += 1;
    }
    for p in in_flight {
        std::hint::black_box(gpu.finish(p).unwrap());
    }
    report(&format!("ketkino: hardware decode -> GPU Lanczos {}x{} RGB48 in CPU memory", dcp.0, dcp.1), n, t);

    let mut r = reader(&path, HwPolicy::Required, false);
    let t = start();
    let mut n = 0;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        std::hint::black_box(convert(&f, &lanczos).unwrap());
        n += 1;
    }
    report(&format!("ketkino: hardware decode (copy) + CPU Lanczos {}x{} RGB48", dcp.0, dcp.1), n, t);

    let mut r = reader(&path, HwPolicy::Required, true);
    let t = start();
    let mut n = 0;
    while let Some(Frame::Video(f)) = r.next_frame().unwrap().filter(|_| n < limit()) {
        std::hint::black_box(gpu.convert_to_texture(&f, &small).unwrap());
        n += 1;
        if n % 4 == 0 {
            gpu.wait().unwrap();
        }
    }
    gpu.wait().unwrap();
    report(&format!("ketkino: hardware decode -> GPU preview {}x{} RGBA8 texture", preview.0, preview.1), n, t);

    let vf_dcp = format!("-vf scale={}:{}:flags=lanczos -f null -pix_fmt rgb48le -", dcp.0, dcp.1);
    ffmpeg(&format!("ffmpeg: software decode + swscale Lanczos {}x{} RGB48", dcp.0, dcp.1), &[&vf_dcp], &path, frames);
    ffmpeg(&format!("ffmpeg: VideoToolbox decode + swscale Lanczos {}x{} RGB48", dcp.0, dcp.1), &["-hwaccel", "videotoolbox", &vf_dcp], &path, frames);
    let vf_prev = format!("-vf scale={}:{}:flags=bilinear -f null -pix_fmt rgba -", preview.0, preview.1);
    ffmpeg(&format!("ffmpeg: software decode + swscale preview {}x{} RGBA", preview.0, preview.1), &[&vf_prev], &path, frames);
    ffmpeg(&format!("ffmpeg: VideoToolbox decode + swscale preview {}x{} RGBA", preview.0, preview.1), &["-hwaccel", "videotoolbox", &vf_prev], &path, frames);

    ffmpeg("ffmpeg: software decode + swscale -> RGBA", &["-f null -pix_fmt rgba -"], &path, frames);
    ffmpeg("ffmpeg: VideoToolbox decode + swscale -> RGBA", &["-hwaccel", "videotoolbox", "-f null -pix_fmt rgba -"], &path, frames);
    ffmpeg("ffmpeg: software decode + swscale -> RGB48", &["-f null -pix_fmt rgb48le -"], &path, frames);
    ffmpeg("ffmpeg: VideoToolbox decode + swscale -> RGB48", &["-hwaccel", "videotoolbox", "-f null -pix_fmt rgb48le -"], &path, frames);
    ffmpeg(
        "ffmpeg: VideoToolbox decode only (frames stay on GPU)",
        &["-hwaccel", "videotoolbox", "-hwaccel_output_format", "videotoolbox_vld", "-f null -"],
        &path,
        frames,
    );
}
