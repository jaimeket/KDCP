//! Wraps a folder of `.j2c` frames into a picture track file, like `asdcp-wrap`:
//! `cargo run -p kdcp-mxf --example wrap -- <j2c dir> <out.mxf> [asset-uuid] [key-hex key-id-uuid]`.
//!
//! Used to compare our output with asdcplib's for the same frames.

use kdcp_core::{FrameRate, Uuid};
use kdcp_mxf::{ContentKey, Essence, PictureInfo, TrackFileWriter, WriterOptions};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, out, rest @ ..] = args.as_slice() else {
        eprintln!("usage: wrap <j2c dir> <out.mxf> [asset-uuid] [key-hex key-id-uuid]");
        std::process::exit(2);
    };
    let mut opts = WriterOptions::default();
    if let Some(asset) = rest.first() {
        opts.asset_id = Uuid::parse_str(asset).expect("asset uuid");
    }
    if let [_, key, key_id] = rest {
        let bytes: Vec<u8> = (0..32)
            .step_by(2)
            .map(|i| u8::from_str_radix(&key[i..i + 2], 16).expect("hex"))
            .collect();
        opts.key = Some(ContentKey {
            id: Uuid::parse_str(key_id).expect("key id"),
            key: bytes.try_into().expect("16 bytes"),
        });
    }
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("dir")
        .map(|e| e.expect("entry").path())
        .collect();
    files.sort();
    let mut w = TrackFileWriter::create(
        out.as_ref(),
        Essence::Picture(PictureInfo {
            edit_rate: FrameRate::FPS_24,
        }),
        opts,
    )
    .expect("create");
    for f in &files {
        w.write_frame(&std::fs::read(f).expect("read"))
            .expect("write");
    }
    let s = w.finish().expect("finish");
    eprintln!("wrote {} frames, {} bytes", s.duration, s.size);
}
