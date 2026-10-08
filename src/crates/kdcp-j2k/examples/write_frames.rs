//! Writes DCI JPEG2000 test frames: `cargo run --release -p kdcp-j2k --example write_frames -- <dir> [count]`.
//!
//! Used to make reference MXFs with asdcplib when developing and checking `kdcp-mxf`.

use kdcp_core::FrameRate;
use kdcp_j2k::{J2kEncoder, J2kParams, OpenJpeg, Xyz12Image};

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().expect("usage: write_frames <dir> [count]"));
    let count: u32 = args.next().map_or(24, |c| c.parse().expect("count"));
    std::fs::create_dir_all(&dir).expect("create dir");
    let params = J2kParams::cinema_2k(150, FrameRate::FPS_24);
    for n in 0..count {
        let mut img = Xyz12Image::new(1998, 1080);
        for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % 1998, i as u32 / 1998);
            let v = ((x + n * 20) % 1998 * 4095 / 1998) as u16;
            *px = [v, (y * 4095 / 1080) as u16, 2000];
        }
        let j2c = OpenJpeg.encode(&img, &params).expect("encode");
        std::fs::write(dir.join(format!("frame_{n:06}.j2c")), j2c).expect("write");
    }
    eprintln!("wrote {count} frames to {}", dir.display());
}
