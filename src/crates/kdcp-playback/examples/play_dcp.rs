//! Plays a DCP headlessly and reports the clock, dropped frames and decode speed:
//! `play_dcp <dcp> [seconds] [--full|--half|--auto] [--null]`.
use std::sync::Arc;
use std::time::{Duration, Instant};

use kdcp_playback::{AudioMode, Composition, Options, Playback, Quality, list_cpls, open_dcp};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::path::PathBuf::from(args.first().expect("usage: play_dcp <dcp> [seconds]"));
    let secs: f64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let quality = if args.iter().any(|a| a == "--full") {
        Quality::Full
    } else if args.iter().any(|a| a == "--half") {
        Quality::Half
    } else {
        Quality::Auto
    };
    let dcp = open_dcp(&dir).expect("open");
    for c in list_cpls(&dcp) {
        println!(
            "CPL {} \"{}\" {} frames, {} reel(s), encrypted: {}",
            c.id, c.title, c.frames, c.reels, c.encrypted
        );
    }
    let comp = Arc::new(Composition::open(&dcp, 0).expect("composition"));
    println!(
        "{}x{} @ {} fps, {} ch @ {} Hz",
        comp.width, comp.height, comp.fps, comp.channels, comp.sample_rate
    );
    let mut p = Playback::new(
        comp,
        Options {
            audio: if args.iter().any(|a| a == "--null") {
                AudioMode::Null
            } else {
                AudioMode::Device
            },
            quality,
            ..Options::default()
        },
    );
    println!("audio device: {}", p.has_audio_device());
    while p.tick().is_none() {
        std::thread::sleep(Duration::from_millis(5));
    }
    p.play();
    let t = Instant::now();
    let mut shown = 0u64;
    while t.elapsed().as_secs_f64() < secs && p.is_playing() {
        if p.tick().is_some() {
            shown += 1;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let s = p.stats();
    println!(
        "{:.1} s wall, clock at frame {} ({:.1} s), shown {}, dropped {}, reduce {}, decode {:.1} ms/frame",
        t.elapsed().as_secs_f64(),
        p.position(),
        p.position() as f64 / 24.0,
        shown,
        s.dropped,
        s.reduce,
        s.decode_ms
    );
}
