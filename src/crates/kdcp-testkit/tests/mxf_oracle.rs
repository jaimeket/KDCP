//! kdcp-mxf output checked by asdcplib, the reference DCP MXF implementation (plan §3).

use std::path::Path;

use kdcp_core::{FrameRate, Uuid};
use kdcp_j2k::{J2kEncoder, J2kParams, OpenJpeg, Xyz12Image};
use kdcp_mxf::mca::{Mca, Soundfield};
use kdcp_mxf::sync::{self, SyncSignal, SyncUnit};
use kdcp_mxf::{
    ContentKey, Descriptor, Essence, ImmersiveInfo, PictureInfo, SoundInfo, TrackFile,
    TrackFileWriter, WriterOptions, ul,
};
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
        mca: Some(Mca::standard(Soundfield::FiveOne, 6, "en").into()),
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

const TT_FONT_ID: &str = "8e7f6f4e-1b2c-4d5e-9f00-112233445566";
const TT_DOC_ID: &str = "4d1f0a8e-6c5b-4a3e-9d2f-aabbccddeeff";

fn tt_xml() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<SubtitleReel xmlns="http://www.smpte-ra.org/schemas/428-7/2010/DCST" xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <Id>urn:uuid:{TT_DOC_ID}</Id>
  <ContentTitleText>Test</ContentTitleText>
  <IssueDate>2026-10-09T12:00:00+00:00</IssueDate>
  <ReelNumber>1</ReelNumber>
  <Language>en</Language>
  <EditRate>24 1</EditRate>
  <TimeCodeRate>24</TimeCodeRate>
  <StartTime>00:00:00:00</StartTime>
  <LoadFont ID="font">urn:uuid:{TT_FONT_ID}</LoadFont>
  <SubtitleList>
    <Font ID="font" Color="FFFFFFFF" Size="42">
      <Subtitle SpotNumber="1" TimeIn="00:00:05:00" TimeOut="00:00:07:00" FadeUpTime="00:00:00:00" FadeDownTime="00:00:00:00">
        <Text Valign="bottom" Vposition="8">Hello</Text>
      </Subtitle>
    </Font>
  </SubtitleList>
</SubtitleReel>
"#
    )
}

/// Stand-in font bytes (the MXF treats the resource as opaque).
fn tt_font() -> Vec<u8> {
    (0..5000u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn write_timed_text(path: &Path, opts: WriterOptions) {
    use kdcp_mxf::{Essence, TimedTextInfo};
    let mut w = TrackFileWriter::create(
        path,
        Essence::TimedText(TimedTextInfo {
            edit_rate: FrameRate::FPS_24,
            duration: 168,
            resource_id: Uuid::parse_str(TT_DOC_ID).unwrap(),
            namespace: "http://www.smpte-ra.org/schemas/428-7/2010/DCST".into(),
            language: "en".into(),
        }),
        opts,
    )
    .unwrap();
    w.write_frame(tt_xml().as_bytes()).unwrap();
    w.write_resource(
        Uuid::parse_str(TT_FONT_ID).unwrap(),
        "application/x-font-opentype",
        &tt_font(),
    )
    .unwrap();
    w.finish().unwrap();
}

#[test]
fn timed_text_unwraps_identically_and_matches_asdcplib_structure() {
    if require(Tool::AsdcpUnwrap).is_none() || require(Tool::Klvwalk).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let asset = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let ours = dir.path().join("ours.mxf");
    write_timed_text(
        &ours,
        WriterOptions {
            asset_id: asset,
            ..WriterOptions::default()
        },
    );
    let info = run_tool(Tool::AsdcpInfo, &["-i", s(&ours)]).unwrap();
    assert!(info.contains("Timed Text, (168 edit units)"), "{info}");

    // Our own reader gets the same document and font back.
    let mut tf = kdcp_mxf::TrackFile::open(&ours).unwrap();
    assert_eq!(tf.duration(), 168);
    assert_eq!(tf.timed_text_xml(None).unwrap(), tt_xml());
    let font_id = Uuid::parse_str(TT_FONT_ID).unwrap();
    assert_eq!(tf.read_resource(font_id, None).unwrap(), tt_font());

    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    run_tool(Tool::AsdcpUnwrap, &[s(&ours), s(&out.join("tt"))]).unwrap();
    // asdcp-unwrap writes the XML to the prefix itself and each font as <uuid> beside it.
    assert_eq!(std::fs::read_to_string(out.join("tt")).unwrap(), tt_xml());
    assert_eq!(std::fs::read(out.join(TT_FONT_ID)).unwrap(), tt_font());

    // The same XML and font through asdcp-wrap (if built with XML support).
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("sub.xml"), tt_xml()).unwrap();
    std::fs::write(src.join(TT_FONT_ID), tt_font()).unwrap();
    let reference = dir.path().join("ref.mxf");
    let wrapped = run_tool(
        Tool::AsdcpWrap,
        &[
            "-L",
            "-a",
            &asset.to_string(),
            s(&src.join("sub.xml")),
            s(&reference),
        ],
    );
    if wrapped.is_err() || !reference.exists() {
        eprintln!("asdcp-wrap without XML support; structure comparison skipped");
        return;
    }
    let a = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&reference)]).unwrap());
    let b = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&ours)]).unwrap());
    assert_eq!(a, b);
}

#[test]
fn encrypted_timed_text_decrypts_in_asdcplib() {
    if require(Tool::AsdcpUnwrap).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let key = ContentKey::generate();
    let ours = dir.path().join("enc.mxf");
    write_timed_text(
        &ours,
        WriterOptions {
            key: Some(key.clone()),
            ..WriterOptions::default()
        },
    );
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let hex: String = key.key.iter().map(|b| format!("{b:02x}")).collect();
    let mut tf = kdcp_mxf::TrackFile::open(&ours).unwrap();
    assert_eq!(tf.key_id(), Some(key.id));
    assert_eq!(tf.timed_text_xml(Some(&key.key)).unwrap(), tt_xml());
    let font_id = Uuid::parse_str(TT_FONT_ID).unwrap();
    assert_eq!(
        tf.read_resource(font_id, Some(&key.key)).unwrap(),
        tt_font()
    );
    run_tool(
        Tool::AsdcpUnwrap,
        &["-m", "-k", &hex, s(&ours), s(&out.join("tt"))],
    )
    .unwrap();
    // asdcp-unwrap writes the XML to the prefix itself and each font as <uuid> beside it.
    assert_eq!(std::fs::read_to_string(out.join("tt")).unwrap(), tt_xml());
    assert_eq!(std::fs::read(out.join(TT_FONT_ID)).unwrap(), tt_font());
}

/// ST 429-10 stereoscopic picture: structurally identical to `asdcp-wrap -3`, and our own
/// reader returns each eye.
#[test]
fn stereoscopic_picture_matches_asdcplib() {
    if require(Tool::AsdcpWrap).is_none() || require(Tool::Klvwalk).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let all = j2c_frames(8);
    let (left, right) = all.split_at(4);
    let asset = Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap();
    let ours = dir.path().join("ours.mxf");
    let mut w = TrackFileWriter::create(
        &ours,
        Essence::Picture(PictureInfo {
            edit_rate: FrameRate::FPS_24,
        }),
        WriterOptions {
            asset_id: asset,
            stereo: true,
            ..WriterOptions::default()
        },
    )
    .unwrap();
    for (l, r) in left.iter().zip(right) {
        w.write_frame(l).unwrap();
        w.write_frame(r).unwrap();
    }
    let summary = w.finish().unwrap();
    assert_eq!(summary.duration, 4);

    let (ld, rd) = (dir.path().join("l"), dir.path().join("r"));
    for (d, frames) in [(&ld, left), (&rd, right)] {
        std::fs::create_dir(d).unwrap();
        for (i, f) in frames.iter().enumerate() {
            std::fs::write(d.join(format!("{i:06}.j2c")), f).unwrap();
        }
    }
    let reference = dir.path().join("ref.mxf");
    run_tool(
        Tool::AsdcpWrap,
        &[
            "-L",
            "-3",
            "-p",
            "24",
            "-a",
            &asset.to_string(),
            s(&ld),
            s(&rd),
            s(&reference),
        ],
    )
    .unwrap();
    assert_eq!(
        std::fs::metadata(&ours).unwrap().len(),
        std::fs::metadata(&reference).unwrap().len()
    );
    let a = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&reference)]).unwrap());
    let b = normalise(&run_tool(Tool::Klvwalk, &["-r", s(&ours)]).unwrap());
    assert_eq!(a, b);

    // Our reader: duration in pairs, 24 fps, both eyes.
    let mut tf = kdcp_mxf::TrackFile::open(&ours).unwrap();
    assert!(tf.is_stereo());
    assert_eq!(tf.duration(), 4);
    assert_eq!(tf.edit_rate(), (24, 1));
    for i in 0..4 {
        assert_eq!(tf.read_eye(i as u64, false, None).unwrap(), left[i]);
        assert_eq!(tf.read_eye(i as u64, true, None).unwrap(), right[i]);
    }
}

fn write_immersive(path: &Path, frames: &[Vec<u8>], first_frame: u32, opts: WriterOptions) {
    let essence = Essence::Immersive(ImmersiveInfo {
        edit_rate: FrameRate::FPS_24,
        version: 1,
        max_channels: Some(10),
        max_objects: Some(118),
        id: Some(Uuid::new_v4()),
        first_frame,
        sample_rate: None,
    });
    let mut w = TrackFileWriter::create(path, essence, opts).unwrap();
    for f in frames {
        w.write_frame(f).unwrap();
    }
    w.finish().unwrap();
}

/// Immersive audio (ST 429-18): the same structure as asdcp-wrap's file but for the track names,
/// each side reads the other's, and encryption opens in asdcplib.
#[test]
fn immersive_audio_matches_asdcplib() {
    if require(Tool::AsdcpWrap).is_none() || require(Tool::Klvwalk).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let frames = kdcp_testkit::iab::frames(30, 24);
    let asset = Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();
    let ours = dir.path().join("ours.mxf");
    let opts = WriterOptions {
        asset_id: asset,
        ..WriterOptions::default()
    };
    write_immersive(&ours, &frames, 0, opts);
    let info = run_tool(Tool::AsdcpInfo, &["-i", "-d", s(&ours)]).unwrap();
    for want in ["(30 edit units)", &format!("AssetUUID: {asset}")] {
        assert!(info.contains(want), "{info}");
    }

    let input = dir.path().join("in");
    std::fs::create_dir(&input).unwrap();
    for (i, f) in frames.iter().enumerate() {
        std::fs::write(input.join(format!("{i:06}.atmos")), f).unwrap();
    }
    let reference = dir.path().join("ref.mxf");
    let id = asset.to_string();
    let args = ["-L", "-p", "24", "-a", &id, s(&input), s(&reference)];
    run_tool(Tool::AsdcpWrap, &args).unwrap();
    // The names differ on purpose, and with them the lengths of the sets that hold them.
    let dump = |p: &Path| -> Vec<String> {
        normalise(&run_tool(Tool::Klvwalk, &["-r", s(p)]).unwrap())
            .into_iter()
            .filter(|l| !["  Name = ", "TrackName = "].iter().any(|n| l.contains(n)))
            .map(|l| {
                if l.contains("(Track)") || l.contains("(SourcePackage)") {
                    "named set".into()
                } else {
                    l
                }
            })
            .collect()
    };
    assert_eq!(dump(&reference), dump(&ours));

    // asdcplib's file in our reader.
    let mut tf = TrackFile::open(&reference).unwrap();
    assert_eq!(
        (tf.asset_id(), tf.duration(), tf.edit_rate()),
        (asset, 30, (24, 1))
    );
    let Descriptor::Immersive {
        version,
        max_channels,
        first_frame,
        ..
    } = *tf.descriptor()
    else {
        panic!("{:?}", tf.descriptor());
    };
    assert_eq!((version, max_channels, first_frame), (Some(1), Some(10), 0));
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(&tf.read_frame(i as u64, None).unwrap(), f);
    }

    // Ours, encrypted, in asdcplib's unwrapper.
    let key = ContentKey::generate();
    let hex: String = key.key.iter().map(|b| format!("{b:02x}")).collect();
    let enc = dir.path().join("enc.mxf");
    let opts = WriterOptions {
        key: Some(key),
        ..WriterOptions::default()
    };
    write_immersive(&enc, &frames, 0, opts);
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    run_tool(
        Tool::AsdcpUnwrap,
        &["-k", &hex, "-m", s(&enc), s(&out.join("f"))],
    )
    .unwrap();
    let mut got: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    got.sort();
    assert_eq!(got.len(), 30);
    for (p, f) in got.iter().zip(&frames) {
        assert_eq!(&std::fs::read(p).unwrap(), f);
    }
}

/// The ST 430-12 sync signal in channel 14 is asdcplib's: the same packets, and the same samples to within rounding.
#[test]
fn sync_signal_matches_asdcplib() {
    if require(Tool::AsdcpWrap).is_none() || require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("in.wav");
    let tone = "anullsrc=r=48000:cl=7.1";
    let args = [
        "-y",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        tone,
        "-t",
        "2",
        "-c:a",
        "pcm_s24le",
        s(&wav),
    ];
    run_tool(Tool::Ffmpeg, &args).unwrap();
    let mxf = dir.path().join("sync.mxf");
    run_tool(Tool::AsdcpWrap, &["-s", "-p", "24", s(&wav), s(&mxf)]).unwrap();
    let mut tf = TrackFile::open(&mxf).unwrap();
    let Descriptor::Sound { channels, .. } = *tf.descriptor() else {
        panic!("{:?}", tf.descriptor());
    };
    let channels = channels as usize;
    let mut ours = SyncSignal::new(tf.asset_id(), FrameRate::FPS_24, 48_000).unwrap();
    for unit in 0..tf.duration() {
        let theirs = tf.read_frame(unit, None).unwrap();
        let read = SyncUnit::read(&theirs, channels, 48_000).expect("a sync packet");
        assert!(
            read.matches(tf.asset_id(), unit, FrameRate::FPS_24),
            "{read:?}"
        );
        let mut mine = vec![0u8; theirs.len()];
        ours.fill(&mut mine, channels);
        let value = |b: &[u8]| i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
        for (i, (a, b)) in mine
            .chunks(channels * 3)
            .zip(theirs.chunks(channels * 3))
            .enumerate()
        {
            let at = sync::CHANNEL * 3;
            let (a, b) = (value(&a[at..]), value(&b[at..]));
            // asdcplib's sine table is rounded: at most 17 of 8,388,607 off.
            assert!((a - b).abs() <= 17, "unit {unit} sample {i}: {a} and {b}");
        }
    }
}
