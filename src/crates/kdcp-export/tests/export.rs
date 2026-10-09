use ffmpeg_next as ff;
use kdcp_export::{ExportOptions, Format, export};
use kdcp_playback::{Composition, open_dcp};
use kdcp_testkit::dcp::{TestDcp, build_test_dcp};

fn check(format: Format, name: &str, half: bool, video: &str, audio: &str) {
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

    ff::init().unwrap();
    let ictx = ff::format::input(&out).unwrap();
    let v = ictx.streams().best(ff::media::Type::Video).expect("video");
    assert_eq!(v.parameters().id().name(), video);
    let a = ictx.streams().best(ff::media::Type::Audio).expect("audio");
    assert_eq!(a.parameters().id().name(), audio);
    let dec = ff::codec::context::Context::from_parameters(v.parameters())
        .unwrap()
        .decoder()
        .video()
        .unwrap();
    let expect_w = if half { 998 } else { 1998 };
    assert_eq!(dec.width(), expect_w);
    // One second of 24 fps video and audio.
    let secs = ictx.duration() as f64 / 1_000_000.0;
    assert!((0.9..1.2).contains(&secs), "duration {secs}");
}

#[test]
fn exports_mp4() {
    if ff::encoder::find_by_name("h264_videotoolbox").is_none() {
        return;
    }
    check(Format::Mp4, "out.mp4", false, "h264", "aac");
}

#[test]
fn exports_prores_half_size() {
    ff::init().unwrap();
    if ff::encoder::find_by_name("prores_ks").is_none() {
        return;
    }
    check(Format::ProRes, "out.mov", true, "prores", "pcm_s24le");
}
