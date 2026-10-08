//! kdcp-mxf output checked by asdcplib, the reference DCP MXF implementation (plan §3).

use std::path::Path;

use kdcp_core::{FrameRate, Uuid};
use kdcp_j2k::{J2kEncoder, J2kParams, OpenJpeg, Xyz12Image};
use kdcp_mxf::mca::{Mca, Soundfield};
use kdcp_mxf::{ContentKey, Essence, PictureInfo, SoundInfo, TrackFileWriter, WriterOptions, ul};
use kdcp_testkit::{Tool, require, run_tool};

fn j2c_frames(n: u32) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| {
            let mut img = Xyz12Image::new(1998, 1080);
            for (p, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let x = p as u32 % 1998;
                *px = [((x + i * 40) % 1998 * 2) as u16, 1500, 2500];
            }
            OpenJpeg
                .encode(&img, &J2kParams::cinema_2k(100, FrameRate::FPS_24))
                .unwrap()
        })
        .collect()
}

fn write_picture(path: &Path, frames: &[Vec<u8>], opts: WriterOptions) {
    let essence = Essence::Picture(PictureInfo {
        edit_rate: FrameRate::FPS_24,
    });
    let mut w = TrackFileWriter::create(path, essence, opts).unwrap();
    for f in frames {
        w.write_frame(f).unwrap();
    }
    w.finish().unwrap();
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn picture_unwraps_identically_and_matches_asdcplib_structure() {
    if require(Tool::AsdcpUnwrap).is_none()
        || require(Tool::Klvwalk).is_none()
        || require(Tool::AsdcpWrap).is_none()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let frames = j2c_frames(6);
    let asset = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let ours = dir.path().join("ours.mxf");
    write_picture(
        &ours,
        &frames,
        WriterOptions {
            asset_id: asset,
            ..WriterOptions::default()
        },
    );

    let info = run_tool(Tool::AsdcpInfo, &["-i", s(&ours)]).unwrap();
    assert!(
        info.contains("JPEG 2000 pictures, (6 edit units)"),
        "{info}"
    );
    assert!(info.contains(&format!("AssetUUID: {asset}")), "{info}");

    run_tool(Tool::AsdcpUnwrap, &[s(&ours), s(&dir.path().join("f"))]).unwrap();
    for (i, f) in frames.iter().enumerate() {
        let got = std::fs::read(dir.path().join(format!("f{i:06}.j2c"))).unwrap();
        assert_eq!(&got, f, "frame {i}");
    }

    // Same frames through asdcp-wrap: the KLV structure must match except IDs, dates and
    // the Identification strings.
    let j2c_dir = dir.path().join("j2c");
    std::fs::create_dir(&j2c_dir).unwrap();
    for (i, f) in frames.iter().enumerate() {
        std::fs::write(j2c_dir.join(format!("{i:06}.j2c")), f).unwrap();
    }
    let reference = dir.path().join("ref.mxf");
    run_tool(
        Tool::AsdcpWrap,
        &[
            "-L",
            "-p",
            "24",
            "-a",
            &asset.to_string(),
            s(&j2c_dir),
            s(&reference),
        ],
    )
    .unwrap();
    assert_eq!(
        std::fs::metadata(&ours).unwrap().len(),
        std::fs::metadata(&reference).unwrap().len(),
        "same file size as asdcplib"
    );
    let a = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&reference)]).unwrap());
    let b = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&ours)]).unwrap());
    assert_eq!(a, b);
}

/// Drops values that legitimately differ between writers.
fn normalise(dump: &str) -> Vec<String> {
    let volatile = [
        "InstanceUID",
        "Date",
        "PackageUID",
        "Company",
        "Product",
        "Version",
        "ThisGeneration",
        "Identification)",
    ];
    let mut out = Vec::new();
    for line in dump.lines() {
        let is_uuid_ref =
            line.trim().len() == 36 && line.trim().chars().filter(|c| *c == '-').count() == 4;
        if is_uuid_ref || volatile.iter().any(|v| line.contains(v)) {
            continue;
        }
        // Strong references are random UUIDs: keep the property name, drop the value.
        let line = match line.split_once(" = ") {
            Some((k, v)) if v.len() == 36 && v.contains('-') => format!("{k} = <uuid>"),
            _ => line.to_string(),
        };
        out.push(line);
    }
    out
}

#[test]
fn encrypted_picture_decrypts_in_asdcplib_with_hmac_check() {
    if require(Tool::AsdcpUnwrap).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let frames = j2c_frames(4);
    let key = ContentKey::generate();
    let path = dir.path().join("enc.mxf");
    write_picture(
        &path,
        &frames,
        WriterOptions {
            key: Some(key.clone()),
            ..WriterOptions::default()
        },
    );

    let hex: String = key.key.iter().map(|b| format!("{b:02x}")).collect();
    run_tool(
        Tool::AsdcpUnwrap,
        &["-k", &hex, "-m", s(&path), s(&dir.path().join("d"))],
    )
    .unwrap();
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(
            &std::fs::read(dir.path().join(format!("d{i:06}.j2c"))).unwrap(),
            f,
            "frame {i}"
        );
    }
    let wrong = run_tool(
        Tool::AsdcpUnwrap,
        &[
            "-k",
            "ffffffffffffffffffffffffffffffff",
            s(&path),
            s(&dir.path().join("x")),
        ],
    );
    assert!(wrong.is_err(), "a wrong key must fail");
}

#[test]
fn sound_unwraps_to_the_same_pcm() {
    if require(Tool::AsdcpUnwrap).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snd.mxf");
    let info = SoundInfo {
        edit_rate: FrameRate::FPS_24,
        sample_rate: 48_000,
        channels: 6,
        channel_assignment: Some(ul::CHANNELS_51),
        mca: None,
    };
    let mut w =
        TrackFileWriter::create(&path, Essence::Sound(info), WriterOptions::default()).unwrap();
    let blocks: Vec<Vec<u8>> = (0..24u32)
        .map(|f| {
            (0..2000 * 6 * 3)
                .map(|i| ((i as u32 * 7 + f) % 251) as u8)
                .collect()
        })
        .collect();
    for b in &blocks {
        w.write_frame(b).unwrap();
    }
    w.finish().unwrap();

    let info = run_tool(Tool::AsdcpInfo, &["-i", s(&path)]).unwrap();
    assert!(info.contains("PCM audio, (24 edit units)"), "{info}");
    run_tool(
        Tool::AsdcpUnwrap,
        &[s(&path), s(&dir.path().join("out.wav"))],
    )
    .unwrap();
    let wav = std::fs::read(dir.path().join("out.wav")).unwrap();
    let data = wav
        .windows(4)
        .position(|w| w == b"data")
        .expect("data chunk")
        + 8;
    assert_eq!(&wav[data..], blocks.concat().as_slice());
}

/// Bv2.1 sound: Wild Track channel assignment plus MCA labels, structurally identical to
/// `asdcp-wrap -w -m "51(L,R,C,LFE,Ls,Rs)"` for the same audio.
#[test]
fn mca_sound_matches_asdcplib() {
    if require(Tool::AsdcpWrap).is_none() || require(Tool::Klvwalk).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let asset = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let blocks: Vec<Vec<u8>> = (0..24u32)
        .map(|f| {
            (0..2000 * 6 * 3)
                .map(|i| ((i as u32 + f) % 199) as u8)
                .collect()
        })
        .collect();

    // Reference: the same PCM as a WAV, wrapped by asdcplib.
    let wav = dir.path().join("in.wav");
    let pcm = blocks.concat();
    let mut w = Vec::new();
    let data_len = pcm.len() as u32;
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&6u16.to_le_bytes());
    w.extend_from_slice(&48_000u32.to_le_bytes());
    w.extend_from_slice(&(48_000u32 * 18).to_le_bytes());
    w.extend_from_slice(&18u16.to_le_bytes());
    w.extend_from_slice(&24u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    w.extend_from_slice(&pcm);
    std::fs::write(&wav, w).unwrap();
    let reference = dir.path().join("ref.mxf");
    run_tool(
        Tool::AsdcpWrap,
        &[
            "-L",
            "-p",
            "24",
            "-w",
            "-m",
            "51(L,R,C,LFE,Ls,Rs)",
            "-g",
            "en",
            "-a",
            &asset.to_string(),
            s(&wav),
            s(&reference),
        ],
    )
    .unwrap();

    let ours = dir.path().join("ours.mxf");
    let info = SoundInfo {
        edit_rate: FrameRate::FPS_24,
        sample_rate: 48_000,
        channels: 6,
        channel_assignment: None,
        mca: Some(Mca::standard(Soundfield::FiveOne, 6, "en")),
    };
    let mut wr = TrackFileWriter::create(
        &ours,
        Essence::Sound(info),
        WriterOptions {
            asset_id: asset,
            ..WriterOptions::default()
        },
    )
    .unwrap();
    for b in &blocks {
        wr.write_frame(b).unwrap();
    }
    wr.finish().unwrap();

    let a = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&reference)]).unwrap());
    let b = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&ours)]).unwrap());
    assert_eq!(a, b);
}
