use kdcp_export::{ExportOptions, Format, export};
use kdcp_playback::{Composition, open_dcp};
use kdcp_testkit::dcp::{TestDcp, build_test_dcp};
use ketkino_core::{CodecId, StreamKind};

fn check(format: Format, name: &str, half: bool, video: CodecId, audio: &str) {
    let dir = tempfile::tempdir().unwrap();
    let dcp_dir = dir.path().join("dcp");
    build_test_dcp(
        &dcp_dir,
        &TestDcp {
            encoder: &kdcp_j2k::OpenJpeg,
            frames: 24,
            encrypt: false,
            signer: None,
            title: "EXPORT-TEST".into(),
        },
    )
    .unwrap();
    let dcp = open_dcp(&dcp_dir).unwrap();
    let comp = Composition::open(&dcp, 0).unwrap();
    let out = dir.path().join(name);
    export(
        &comp,
        &out,
        &ExportOptions {
            format,
            half_size: half,
            ..ExportOptions::default()
        },
        &|_, _| {},
        &|| false,
    )
    .unwrap();

    // Read back with Ketkino's demuxer: the streams, the size, one second of picture and sound.
    let mut dmx = ketkino_format::open_path(&out).unwrap();
    let info = dmx.info().clone();
    let v = info
        .streams
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .expect("video");
    assert_eq!(v.codec, video);
    let expect_w = if half { 998 } else { 1998 };
    assert_eq!(v.video.as_ref().unwrap().width, expect_w);
    let a = info
        .streams
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .expect("audio");
    assert_eq!(a.codec.name(), audio);
    let secs = info.duration.expect("duration").seconds();
    assert!((0.9..1.2).contains(&secs), "duration {secs}");
    let mut pictures = 0;
    while let Some(p) = dmx.read_packet().unwrap() {
        if p.stream == v.index {
            pictures += 1;
        }
    }
    assert_eq!(pictures, 24);

    // An independent decoder must accept the file, when one is around.
    if let Some(ffmpeg) = kdcp_testkit::require(kdcp_testkit::Tool::Ffmpeg) {
        let status = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&out)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(
            status.status.success() && status.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
    }
}

#[test]
fn exports_mp4() {
    check(Format::Mp4, "out.mp4", false, CodecId::H264, "aac");
}

#[test]
fn exports_prores_half_size() {
    check(
        Format::ProRes,
        "out.mov",
        true,
        CodecId::ProRes,
        "pcm_s24le",
    );
}
