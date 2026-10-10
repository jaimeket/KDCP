//! Times the Editor preview path: raw decode (to RGB48) vs the whole `Previewer::frame`.
//! `cargo run --release -p kdcp-pipeline --example preview_bench -- <media> [frames]`
use std::time::Instant;

use kdcp_media::StreamSelection;
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::preview::Previewer;
use kdcp_project::{Content, Film};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = std::path::PathBuf::from(args.next().expect("media file"));
    let n: u64 = args.next().map_or(120, |s| s.parse().unwrap());

    // KDCP_DECODER=ffmpeg|ketkino picks the decoder (default: Ketkino, FFmpeg as fallback).
    let mut src = kdcp_media::open_movie(
        &path,
        StreamSelection {
            video: true,
            audio: None,
        },
    )?;
    let t = Instant::now();
    for _ in 0..n {
        src.next_video()?;
    }
    let d = t.elapsed().as_secs_f64();
    println!("decode only (to RGB48): {:.1} fps", n as f64 / d);

    let mut film = Film::new("bench");
    let mut c = Content::new(path);
    examine_content(&mut c, film.audio.channels)?;
    film.content.push(c);
    let mut p = Previewer::new(&film);
    p.frame(0)?;
    let t = Instant::now();
    for i in 1..=n {
        p.frame(i)?;
    }
    let d = t.elapsed().as_secs_f64();
    println!("Previewer::frame:       {:.1} fps", n as f64 / d);
    let mut p = Previewer::new_scaled(&film, 1280);
    p.frame(0)?;
    let t = Instant::now();
    for i in 1..=n {
        p.frame(i)?;
    }
    let d = t.elapsed().as_secs_f64();
    println!("Previewer scaled (1280): {:.1} fps", n as f64 / d);
    Ok(())
}
