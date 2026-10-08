//! JPEG2000 encode speed (plan Phase 1). Run: `cargo bench -p kdcp-j2k`.
//!
//! `single_frame` is one core's time per frame. `parallel_48_frames` encodes a reel-sized batch
//! on all cores the way the pipeline will, giving real frames per second.

use criterion::{Criterion, criterion_group, criterion_main};
use kdcp_core::FrameRate;
use kdcp_j2k::{J2kEncoder, J2kParams, OpenJpeg, Xyz12Image};
use rayon::prelude::*;

/// Natural-ish content: gradients, edges and fine texture, so rate control has real work.
fn frame(w: u32, h: u32, seed: u32) -> Xyz12Image {
    let mut img = Xyz12Image::new(w, h);
    for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let noise = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503) ^ seed) % 200;
        let edge = if ((x + seed) / 97 + y / 61).is_multiple_of(2) {
            0
        } else {
            700
        };
        px[0] = ((x * 3000 / w) + noise + edge).min(4095) as u16;
        px[1] = ((y * 3000 / h) + noise).min(4095) as u16;
        px[2] = (1500 + noise + edge / 2) as u16;
    }
    img
}

fn bench(c: &mut Criterion) {
    let params = J2kParams::cinema_2k(150, FrameRate::FPS_24);
    let one = frame(1998, 1080, 1);
    let mut g = c.benchmark_group("j2k_2k_flat_150mbps");
    g.sample_size(10);
    g.bench_function("single_frame", |b| {
        b.iter(|| OpenJpeg.encode(&one, &params).unwrap())
    });
    let batch: Vec<_> = (0..48).map(|s| frame(1998, 1080, s)).collect();
    g.bench_function("parallel_48_frames", |b| {
        b.iter(|| {
            batch
                .par_iter()
                .map(|f| OpenJpeg.encode(f, &params).unwrap().len())
                .sum::<usize>()
        })
    });
    g.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
