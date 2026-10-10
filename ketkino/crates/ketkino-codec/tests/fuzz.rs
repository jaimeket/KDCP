//! Mutation fuzzing of every demuxer and decoder (ketkino.md §8, K1 acceptance).
//!
//! Each seed in `fuzz/` (a few KB per codec and container) is corrupted in many ways and pushed
//! through demux and decode. A case fails on a panic, a hang (no result within the deadline) or a
//! runaway allocation. Failing inputs are saved so they can be replayed.
//!
//! `KETKINO_FUZZ_SECONDS=600 cargo test --release -p ketkino-codec --test fuzz -- --nocapture`
//! runs longer (default: a short pass per seed). `KETKINO_FUZZ_SEED` replays one seed number.

use ketkino_codec::{HwPolicy, StreamReader};
use ketkino_core::{ByteSource, Error, MemorySource};
use ketkino_testkit::corpus_dir;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Counts live and peak heap bytes, to catch inputs that make a decoder allocate wildly.
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator, only adding counters.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: same contract as `System.alloc`.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let now = LIVE.fetch_add(l.size(), Ordering::Relaxed) + l.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        // SAFETY: same contract as `System.dealloc`.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        // SAFETY: same contract as `System.realloc`.
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            LIVE.fetch_sub(l.size(), Ordering::Relaxed);
            let now = LIVE.fetch_add(new, Ordering::Relaxed) + new;
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        q
    }
}
#[global_allocator]
static A: Counting = Counting;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
}

/// One corrupted copy of `seed`.
fn mutate(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut d = seed.to_vec();
    for _ in 0..1 + rng.below(3) {
        match rng.below(8) {
            // Flip a few bits anywhere.
            0 | 1 => (0..1 + rng.below(16)).for_each(|_| {
                let i = rng.below(d.len());
                d[i] ^= 1 << rng.below(8);
            }),
            // Hit the headers (the first and last few KB) harder.
            2 | 3 => (0..1 + rng.below(8)).for_each(|_| {
                let i = if rng.below(2) == 0 { rng.below(d.len().min(4096)) } else { d.len() - 1 - rng.below(d.len().min(4096)) };
                d[i] = rng.next() as u8;
            }),
            // Truncate.
            4 => d.truncate(rng.below(d.len()).max(1)),
            // Zero a run.
            5 => {
                let (s, n) = (rng.below(d.len()), 1 + rng.below(512));
                (s..(s + n).min(d.len())).for_each(|i| d[i] = 0);
            }
            // Set a run to 0xFF (huge sizes and counts).
            6 => {
                let (s, n) = (rng.below(d.len()), 1 + rng.below(8));
                (s..(s + n).min(d.len())).for_each(|i| d[i] = 0xFF);
            }
            // Duplicate a chunk elsewhere.
            _ => {
                let (s, n) = (rng.below(d.len()), 1 + rng.below(1024));
                let chunk: Vec<u8> = d[s..(s + n).min(d.len())].to_vec();
                let at = rng.below(d.len());
                d.splice(at..at, chunk);
            }
        }
        if d.is_empty() {
            d.push(0);
        }
    }
    d
}

/// Demuxes and decodes everything in `data`, capped at a few hundred packets.
fn exercise(data: Vec<u8>) {
    let src: Arc<dyn ByteSource> = Arc::new(MemorySource(data));
    let Ok(demux) = ketkino_format::open(src.clone()) else { return };
    let streams = demux.info().streams.len();
    drop(demux);
    for s in 0..streams.min(4) {
        let Ok(demux) = ketkino_format::open(src.clone()) else { return };
        let Ok(mut r) = StreamReader::with_policy(demux, s, HwPolicy::Off) else { continue };
        for _ in 0..64 {
            match r.next_frame() {
                Ok(Some(_)) => {}
                Ok(None) | Err(Error::Eof) => break,
                Err(_) => {}
            }
        }
    }
    // Raw packet reading, past the decoders.
    if let Ok(mut d) = ketkino_format::open(src) {
        for _ in 0..400 {
            if !matches!(d.read_packet(), Ok(Some(_))) {
                break;
            }
        }
    }
}

const DEADLINE: Duration = Duration::from_secs(20);
const MAX_HEAP: usize = 1536 << 20;

fn run_case(name: &str, seed_no: u64, data: Vec<u8>) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let copy = data.clone();
    let panics_before = ketkino_core::caught_panics();
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let r = std::panic::catch_unwind(|| exercise(copy));
            let _ = tx.send(r.map_err(|e| {
                e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "panic".into())
            }));
        })
        .unwrap();
    let outcome = match rx.recv_timeout(DEADLINE) {
        Ok(Ok(())) if ketkino_core::caught_panics() > panics_before => Err("a panic was caught by the demuxer/decoder guard (a bug)".to_string()),
        Ok(Ok(())) => {
            let peak = PEAK.load(Ordering::Relaxed);
            if peak > MAX_HEAP { Err(format!("allocated {} MB", peak >> 20)) } else { Ok(()) }
        }
        Ok(Err(p)) => Err(format!("panic: {p}")),
        Err(_) => Err(format!("no result after {} s (hang?)", DEADLINE.as_secs())),
    };
    if let Err(why) = &outcome {
        let dir = std::env::temp_dir().join("ketkino-fuzz-failures");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("{}-{seed_no}", name.replace('/', "_")));
        let _ = std::fs::write(&file, &data);
        return Err(format!("{name} seed {seed_no}: {why} (input saved to {})", file.display()));
    }
    Ok(())
}

#[test]
fn mutated_files_never_panic_hang_or_balloon() {
    let dir = corpus_dir().join("fuzz");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!("SKIPPED: no fuzz seeds (cargo xtask fetch-corpus)");
        return;
    };
    let mut seeds: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| !p.file_name().unwrap().to_string_lossy().starts_with("tmp-")).collect();
    seeds.sort();
    seeds.extend(
        [
            "chromium/bear-av1.mp4",
            "chromium/bear-av1.webm",
            "gen/flac_stereo.flac",
            "gen/mp3_stereo.mp3",
            "gen/vorbis_stereo.ogg",
            "gen/opus_stereo.opus",
            "gen/flac_in_ogg.oga",
            "gen/pcm16_stereo.aiff",
            "images/png8/f_0001.png",
            "images/tiff16/f_0001.tif",
            "images/jpeg/f_0001.jpg",
            "images/dpx10/f_0001.dpx",
        ]
        .map(|n| corpus_dir().join(n))
        .into_iter()
        .filter(|p| p.exists()),
    );
    let total: f64 = std::env::var("KETKINO_FUZZ_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let per_seed = if total > 0.0 { Duration::from_secs_f64(total / seeds.len() as f64) } else { Duration::ZERO };
    let min_cases = if total > 0.0 { 1 } else { 150 };
    let only: Option<u64> = std::env::var("KETKINO_FUZZ_SEED").ok().and_then(|v| v.parse().ok());
    let mut failures = Vec::new();
    let mut cases = 0u64;
    for path in &seeds {
        let name = path.strip_prefix(corpus_dir()).unwrap().display().to_string();
        let seed = std::fs::read(path).unwrap();
        let start = Instant::now();
        let mut n = 0u64;
        while n < min_cases || start.elapsed() < per_seed {
            n += 1;
            if only.is_some_and(|o| o != n) {
                continue;
            }
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ n.wrapping_mul(0xBF58_476D_1CE4_E5B9));
            let data = mutate(&seed, &mut rng);
            cases += 1;
            if let Err(e) = run_case(&name, n, data) {
                eprintln!("FAIL {e}");
                failures.push(e);
                if failures.len() >= 20 {
                    break;
                }
            }
        }
    }
    eprintln!("fuzzed {} seeds, {cases} cases, {} failures", seeds.len(), failures.len());
    assert!(failures.is_empty(), "{} failing inputs:\n{}", failures.len(), failures.join("\n"));
}
