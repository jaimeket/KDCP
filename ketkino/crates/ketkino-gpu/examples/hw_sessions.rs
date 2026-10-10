//! Does the media engine have headroom beyond one session? N threads decode the same file at once.
//! `cargo run --release -p ketkino-gpu --example hw_sessions -- <file> <threads> <frames>`

use ketkino_codec::{DecoderOptions, Frame, HwPolicy, StreamReader};
use ketkino_core::{FileSource, StreamKind};
use std::sync::Arc;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args[1].clone();
    let threads: usize = args[2].parse().unwrap();
    let frames: usize = args[3].parse().unwrap();
    let t = Instant::now();
    let total: usize = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|i| {
                let path = path.clone();
                s.spawn(move || {
                    let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
                    let v = demux.info().streams.iter().position(|s| s.kind == StreamKind::Video).unwrap();
                    let mut r = StreamReader::with_options(demux, v, DecoderOptions { hw: HwPolicy::Required, gpu_surfaces: true }).unwrap();
                    // Different starting points so the sessions don't share a cache.
                    let tb = r.stream().time_base;
                    let step: i64 = std::env::var("STEP").ok().and_then(|v| v.parse().ok()).unwrap_or(30);
                    r.seek(ketkino_core::Timestamp::new((i as i64 * step) * tb.den / tb.num.max(1), tb)).unwrap();
                    let mut n = 0;
                    while let Some(Frame::Video(f)) = r.next_frame().unwrap() {
                        std::hint::black_box(f);
                        n += 1;
                        if n == frames {
                            break;
                        }
                    }
                    n
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    let s = t.elapsed().as_secs_f64();
    println!("{threads} session(s): {total} frames in {s:.2} s = {:.1} fps total", total as f64 / s);
}
