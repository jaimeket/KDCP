//! Synthetic immersive audio: valid ST 2098-2 frames without beds or objects, told apart by the
//! bytes in their preambles (whose content the standard leaves open).

use std::path::Path;

use kdcp_core::{FrameRate, Uuid};
use kdcp_mxf::{Essence, ImmersiveInfo, TrackFileWriter, WriterOptions};

/// `n` frames of growing size.
pub fn frames(n: usize, fps: u32) -> Vec<Vec<u8>> {
    let fps = FrameRate::new(fps).expect("a DCP rate");
    let rate = kdcp_mxf::iab::rate_code(fps).expect("an immersive audio rate");
    (0..n)
        .map(|i| {
            let preamble: Vec<u8> = (0..100 + i * 13)
                .map(|k| ((i * 7 + k) % 251) as u8)
                .collect();
            // IAFrame, 4 bytes: version 1, 48 kHz 24-bit, nothing rendered, no children.
            let ia = [0x08, 4, 1, 0x10 | rate, 0, 0];
            let mut f = vec![1];
            f.extend((preamble.len() as u32).to_be_bytes());
            f.extend(preamble);
            f.push(2);
            f.extend((ia.len() as u32).to_be_bytes());
            f.extend(ia);
            f
        })
        .collect()
}

/// A track file as a mixing stage delivers it.
pub fn write(path: &Path, frames: &[Vec<u8>], fps: u32, first_frame: u32) -> Uuid {
    let options = WriterOptions::default();
    let id = options.asset_id;
    let info = ImmersiveInfo {
        edit_rate: FrameRate::new(fps).expect("a DCP rate"),
        version: 1,
        max_channels: Some(10),
        max_objects: Some(118),
        id: Some(Uuid::from_u128(77)),
        first_frame,
        sample_rate: None,
    };
    let mut w = TrackFileWriter::create(path, Essence::Immersive(info), options).unwrap();
    for f in frames {
        w.write_frame(f).unwrap();
    }
    w.finish().unwrap();
    id
}
