//! MQ coder speed in isolation: `cargo run --release -p kdcp-j2k --example bench_mq`.
use kdcp_j2k::native::mq::MqEncoder;
fn main() {
    let mut seed = 1u64;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // Mix like Tier-1: mostly skewed ZC symbols, some near-random refinement/sign bits.
    let syms: Vec<(usize, u8)> = (0..20_000_000)
        .map(|_| {
            let r = rnd();
            let cx = (r % 19) as usize;
            let p = if cx >= 9 { 48 } else { 8 + cx as u64 * 3 };
            (cx, u8::from((r >> 32) % 100 < p))
        })
        .collect();
    for _ in 0..3 {
        let t = std::time::Instant::now();
        let mut total = 0;
        for chunk in syms.chunks(3500) {
            let mut mq = MqEncoder::new();
            for &(cx, d) in chunk {
                mq.encode(cx, d);
            }
            total += mq.flush().len();
        }
        let ns = t.elapsed().as_nanos() as f64 / syms.len() as f64;
        println!("{ns:.2} ns/symbol ({} KB out)", total / 1024);
    }
    interleaved(&syms);
    // Same symbols, all predictable (MPS of a stable context): the floor without mispredicts.
    let easy: Vec<(usize, u8)> = syms.iter().map(|&(cx, _)| (cx, 0)).collect();
    let t = std::time::Instant::now();
    let mut mq = MqEncoder::new();
    for &(cx, d) in &easy {
        mq.encode(cx, d);
    }
    let n = mq.flush().len();
    println!(
        "all-MPS: {:.2} ns/symbol ({n} B)",
        t.elapsed().as_nanos() as f64 / easy.len() as f64
    );
}

/// Two independent encoders in lockstep: how much instruction-level parallelism is left?
fn interleaved(syms: &[(usize, u8)]) {
    for _ in 0..3 {
        let t = std::time::Instant::now();
        let mut total = 0;
        for chunk in syms.chunks(7000) {
            let (x, y) = chunk.split_at(chunk.len() / 2);
            let mut m1 = MqEncoder::new();
            let mut m2 = MqEncoder::new();
            for (&(c1, d1), &(c2, d2)) in x.iter().zip(y) {
                m1.encode(c1, d1);
                m2.encode(c2, d2);
            }
            total += m1.flush().len() + m2.flush().len();
        }
        let ns = t.elapsed().as_nanos() as f64 / syms.len() as f64;
        println!("interleaved: {ns:.2} ns/symbol ({} KB out)", total / 1024);
    }
}
