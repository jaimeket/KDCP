//! Phase 1 acceptance (plan §8): media → fit → XYZ → JPEG2000, plus the audio chain.
//!
//! Generates a 48-frame 1080p clip, decodes it with Ketkino, fits each frame into Flat 2K,
//! converts to 12-bit X'Y'Z', encodes DCI JPEG2000, checks every codestream against the
//! profile, and has the independent `opj_decompress` decode them.

use kdcp_audio::{ChannelMap, FrameBlocker, Resampler, pack_24le};
use kdcp_core::FrameRate;
use kdcp_image::Crop;
use kdcp_image::colour::{ColourConversion, XyzConverter};
use kdcp_image::fit::{FitMode, FitParams};
use kdcp_image::place::{FrameSettings, process_frame};
use kdcp_j2k::inspect::{dci_violations, parse};
use kdcp_j2k::{J2kDecoder, J2kEncoder, J2kParams, OpenJpeg};
use kdcp_media::{KetkinoBackend, MediaBackend, StreamSelection};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, opj_decompress, require};
use rayon::prelude::*;

#[test]
fn bars_to_dci_jpeg2000_flat_2k() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let spec = ClipSpec {
        frame_rate: "24".into(),
        seconds: 2.0,
        ..ClipSpec::default()
    };
    let clip = generate_clip(dir.path(), "bars.mov", &spec).unwrap();

    let mut src = KetkinoBackend
        .open(
            &clip,
            StreamSelection {
                video: true,
                audio: None,
            },
        )
        .unwrap();
    let mut frames = Vec::new();
    while let Some(f) = src.next_video().unwrap() {
        frames.push(f.image);
    }
    assert_eq!(frames.len(), 48);

    let settings = FrameSettings {
        crop: Crop::default(),
        fit: FitParams::new((0, 0), (1998, 1080), FitMode::Fit),
    };
    let converter = XyzConverter::new(&ColourConversion::REC709);
    let params = J2kParams::cinema_2k(150, FrameRate::FPS_24);

    let start = std::time::Instant::now();
    let codestreams: Vec<Vec<u8>> = frames
        .par_iter()
        .map(|rgb| {
            let xyz = process_frame(rgb, &settings, &converter).unwrap();
            OpenJpeg.encode(&xyz, &params).unwrap()
        })
        .collect();
    eprintln!(
        "processed + encoded 48 frames in {:.2?} ({:.1} fps, debug build for kdcp crates)",
        start.elapsed(),
        48.0 / start.elapsed().as_secs_f64()
    );

    for (i, j2c) in codestreams.iter().enumerate() {
        let info = parse(j2c).unwrap();
        assert_eq!(
            (info.width, info.height, info.rsiz),
            (1998, 1080, 3),
            "frame {i}"
        );
        assert_eq!(
            dci_violations(&info, &params),
            Vec::<String>::new(),
            "frame {i}"
        );
    }

    // Our decoder: the pillarbox bars must be black and the picture must not be.
    let decoded = OpenJpeg.decode(&codestreams[0], 0).unwrap();
    assert_eq!(decoded.pixel(10, 540), [0, 0, 0], "left bar");
    assert_ne!(decoded.pixel(999, 300), [0, 0, 0], "picture");

    // Independent decoder: OpenJPEG's command-line tool must agree with ours sample for sample.
    if require(Tool::OpjDecompress).is_some() {
        for i in [0, 47] {
            let path = dir.path().join(format!("frame{i:02}.j2c"));
            std::fs::write(&path, &codestreams[i]).unwrap();
            let planar = opj_decompress(&path, dir.path()).unwrap();
            let ours = OpenJpeg.decode(&codestreams[i], 0).unwrap();
            let n = 1998 * 1080;
            assert_eq!(planar.len(), n * 3);
            for (p, px) in ours.data().as_chunks::<3>().0.iter().enumerate() {
                assert_eq!(
                    *px,
                    [planar[p], planar[n + p], planar[2 * n + p]],
                    "frame {i} pixel {p}"
                );
            }
        }
    }
}

#[test]
fn stereo_audio_to_51_frame_blocks() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let spec = ClipSpec {
        frame_rate: "24".into(),
        seconds: 2.0,
        audio_rate: 44_100,
        ..ClipSpec::default()
    };
    let clip = generate_clip(dir.path(), "tone.mov", &spec).unwrap();
    let mut src = KetkinoBackend
        .open(
            &clip,
            StreamSelection {
                video: false,
                audio: Some(0),
            },
        )
        .unwrap();

    let mut resampler = Resampler::new(44_100, 48_000, 2).unwrap();
    let map = ChannelMap::default_for(2, 6);
    let mut blocker = FrameBlocker::new(
        6,
        FrameRate::FPS_24.samples_per_frame(48_000).unwrap() as usize,
    );
    let mut blocks = Vec::new();
    let mut feed = |samples: Vec<f32>, blocks: &mut Vec<Vec<f32>>| {
        let mapped = map.apply(&samples, 1.0).unwrap();
        blocks.extend(blocker.push(&mapped));
    };
    while let Some(a) = src.next_audio().unwrap() {
        assert_eq!((a.channels, a.sample_rate), (2, 44_100));
        feed(resampler.push(&a.samples).unwrap(), &mut blocks);
    }
    feed(resampler.flush().unwrap(), &mut blocks);
    blocks.extend(blocker.flush());

    assert_eq!(blocks.len(), 48, "one block per video frame");
    let packed = pack_24le(&blocks[10]);
    assert_eq!(packed.len(), 2000 * 6 * 3);
    // L and R carry the tones; C, LFE, Ls, Rs are silent.
    let channel_peak = |c: usize| {
        blocks[10]
            .iter()
            .skip(c)
            .step_by(6)
            .fold(0.0f32, |m, s| m.max(s.abs()))
    };
    assert!(channel_peak(0) > 0.05 && channel_peak(1) > 0.05);
    assert!((2..6).all(|c| channel_peak(c) == 0.0));
}
