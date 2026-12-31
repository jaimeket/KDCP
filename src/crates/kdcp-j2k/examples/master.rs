//! Size, speed and quality of masters against the DCI encoder on real frames.
//! `master <rgb48le file> <width> <height> <out folder>` (frames from
//! `ffmpeg … -pix_fmt rgb48le -f rawvideo`). Writes the first frame of each kind as `.j2c`.

use std::time::Instant;

use kdcp_core::FrameRate;
use kdcp_j2k::{
    Chroma, Coding, J2kEncoder, J2kParams, MasterParams, OpenJpeg, PlanarImage, Quality,
    encode_master, imf_rsiz, native::NativeEncoder,
};
use rayon::prelude::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (w, h): (u32, u32) = (a[2].parse().unwrap(), a[3].parse().unwrap());
    let out = std::path::Path::new(&a[4]);
    let raw = std::fs::read(&a[1]).unwrap();
    let frames: Vec<Vec<u16>> = raw
        .chunks_exact(w as usize * h as usize * 6)
        .map(|f| {
            f.as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes(*b))
                .collect()
        })
        .collect();
    let n = frames.len();
    println!("{n} frames of {w}×{h}, 8 in flight");
    let run = |name: &str, encode: &(dyn Fn(&[u16]) -> Vec<u8> + Sync)| {
        let t = Instant::now();
        let streams: Vec<Vec<u8>> = frames.par_iter().map(|f| encode(f)).collect();
        let s = t.elapsed().as_secs_f64();
        let bytes: usize = streams.iter().map(Vec::len).sum();
        println!(
            "{name:28} {:6.1} fps {:7.0} kB/frame {:6.0} Mbit/s at 24 fps",
            n as f64 / s,
            bytes as f64 / n as f64 / 1e3,
            bytes as f64 / n as f64 * 8.0 * 24.0 / 1e6
        );
        std::fs::write(
            out.join(format!("{}.j2c", name.replace([' ', ':'], "_"))),
            &streams[0],
        )
        .unwrap();
        streams
    };
    let native = NativeEncoder::new();
    let dci = J2kParams::cinema_2k(250, FrameRate::FPS_24).with_quality(Quality::Maximum);
    run("DCI 2K Maximum 250", &|f| {
        let v = f.iter().map(|v| v >> 4).collect();
        let x = kdcp_j2k::Xyz12Image::from_vec(w, h, v).unwrap();
        native.encode(&x, &dci).unwrap()
    });
    let planar = |f: &[u16], depth: u8, chroma: Chroma| {
        let shift = 16 - depth;
        let step = if chroma == Chroma::Half { 2 } else { 1 };
        PlanarImage {
            width: w,
            height: h,
            depth,
            chroma,
            planes: [0, 1, 2].map(|c| {
                f.as_chunks::<3>()
                    .0
                    .iter()
                    .step_by(if c > 0 { step } else { 1 })
                    .map(|p| p[c] >> shift)
                    .collect()
            }),
        }
    };
    for (name, depth, chroma, mbps) in [
        ("Lossless 12 bit 4:4:4", 12, Chroma::Full, None),
        ("Lossless 10 bit 4:4:4", 10, Chroma::Full, None),
        ("Lossless 10 bit 4:2:2", 10, Chroma::Half, None),
        ("Lossy 12 bit 4:4:4 800", 12, Chroma::Full, Some(800)),
        ("Lossy 10 bit 4:2:2 400", 10, Chroma::Half, Some(400)),
    ] {
        let coding = match mbps {
            None => Coding::Lossless,
            Some(m) => Coding::Lossy {
                max_bytes: m * 1_000_000 / 8 / 24,
            },
        };
        let params = MasterParams {
            coding,
            colour_transform: chroma == Chroma::Full,
            rsiz: imf_rsiz(w, h, chroma, depth, 24.0, coding).unwrap(),
        };
        let streams = run(name, &|f| {
            encode_master(&planar(f, depth, chroma), &params).unwrap()
        });
        if mbps.is_none() {
            assert!(
                OpenJpeg.decode_planar(&streams[0]).unwrap() == planar(&frames[0], depth, chroma)
            );
        }
    }
}
