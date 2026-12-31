//! Phase 13, Q4: sign language video (ISDCF Document 13) from a VP9 file into sound channel 15
//! and back out, through making, playback, editing and KDMs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kdcp_core::{FrameRate, Timestamp};
use kdcp_crypto::{ChainSpec, generate_chain};
use kdcp_dcp::cpl::ContentKind;
use kdcp_dcp::reader::Dcp;
use kdcp_media::sign_language::{self as sl, SignLanguageVideo};
use kdcp_media::{StreamSelection, open_movie};
use kdcp_pipeline::edit::{EditContext, EditOptions, edit_dcp};
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::{MakeOptions, kdm, make_dcp};
use kdcp_playback::{Composition, SignView};
use kdcp_project::{Content, Film, SignLanguage};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, require, run_tool};

/// Runs the command the error messages recommend on a moving test picture.
fn sign_video(dir: &Path, name: &str, seconds: &str, change: &[(&str, &str)]) -> PathBuf {
    let out = dir.join(name);
    let mut command = sl::FFMPEG_HINT.replace(
        "-i <video>",
        &format!("-f lavfi -t {seconds} -i testsrc2=size=1280x720:rate=30"),
    );
    for (from, to) in change {
        assert!(command.contains(from), "{from}");
        command = command.replace(from, to);
    }
    let command = command.replace("sign.webm", "").replace('"', "");
    let mut args: Vec<&str> = command.split_whitespace().skip(1).collect();
    args.extend(["-y", "-loglevel", "error", out.to_str().unwrap()]);
    run_tool(Tool::Ffmpeg, &args).unwrap();
    out
}

fn film(dir: &Path, seconds: f64) -> Film {
    let spec = ClipSpec {
        seconds,
        ..ClipSpec::default()
    };
    let clip = generate_clip(dir, "clip.mov", &spec).unwrap();
    let mut film = Film::new("Sign Test");
    film.dcp.content_kind = ContentKind::Test;
    // Not 24: the signer's video stays at 24 fps whatever the DCP's rate.
    film.dcp.frame_rate = Some(FrameRate::new(25).unwrap());
    film.isdcf.rating = Some("NR".into());
    film.audio.channels = 16;
    let mut c = Content::new(clip);
    examine_content(&mut c, 16).unwrap();
    film.content.push(c);
    film
}

fn channel(comp: &Composition) -> Vec<u8> {
    (0..comp.frames)
        .flat_map(|f| comp.data_channel(f, sl::CHANNEL).unwrap())
        .collect()
}

fn accept(dcp: &Path) {
    if require(Tool::ClairMeta).is_some() {
        let dcp = dcp.to_str().unwrap();
        let args = ["check", "-type", "dcp", "-format", "json", dcp];
        let out = run_tool(Tool::ClairMeta, &args).unwrap();
        let r: serde_json::Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
        assert!(r["valid"].as_bool().unwrap(), "ClairMeta: {r:#}");
    }
    if require(Tool::DcpVerify).is_some() {
        let out = run_tool(Tool::DcpVerify, &["-q", dcp.to_str().unwrap()]).unwrap();
        assert!(out.trim().is_empty(), "dcpverify:\n{out}");
    }
}

/// Waits for the decoder thread.
fn picture(view: &SignView, frame: u64) -> Vec<u8> {
    let start = Instant::now();
    loop {
        if let Some(p) = view.picture(frame) {
            assert_eq!((p.width, p.height), (sl::WIDTH, sl::HEIGHT));
            return p.rgba.clone();
        }
        assert!(start.elapsed() < Duration::from_secs(20), "frame {frame}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn sign_language_video_survives_make_playback_and_trims() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let sign = sign_video(dir.path(), "sign.webm", "6", &[]);
    let mut film = film(dir.path(), 6.0);
    film.sign_language = Some(SignLanguage {
        path: sign.clone(),
        language: "ssp".into(),
    });
    let from = Timestamp::now().add_seconds(-86_400);
    let signer = generate_chain(&ChainSpec::kdcp_signer(from)).unwrap();
    let project = dir.path().join("project");
    film.save(&project).unwrap();
    let opts = MakeOptions {
        project_dir: Some(project.clone()),
        signer: Some(&signer),
        ..MakeOptions::default()
    };
    let made = make_dcp(&film, &opts).unwrap();
    assert!(made.report.as_ref().unwrap().is_ok(), "{:#?}", made.report);
    assert!(made.warnings.is_empty(), "{:?}", made.warnings);
    accept(&made.dir);

    // Every picture of the file, as an ordinary decode gives them.
    let mut src = open_movie(&sign, StreamSelection::default()).unwrap();
    let mut expected = Vec::new();
    while let Some(f) = src.next_video().unwrap() {
        expected.push(f.image);
    }
    assert_eq!(expected.len(), 144);

    let dcp = Dcp::open(&made.dir).unwrap();
    let m = dcp.cpls[0].cpl.metadata.as_ref().unwrap();
    assert_eq!(m.sign_language.as_deref(), Some("ssp"));
    assert_eq!(
        m.main_sound_configuration,
        "51/L,R,C,LFE,Ls,Rs,HI,VIN,-,-,-,-,-,-,SLVS,-"
    );
    let comp = Arc::new(Composition::open(&dcp, 0).unwrap());
    let data = channel(&comp);
    let blocks = sl::find_blocks(&data);
    let at: Vec<_> = blocks.iter().map(|b| (b.offset, b.length)).collect();
    assert_eq!(at, [(0, 288_000), (288_000, 288_000), (576_000, 288_000)]);
    // Random access: a block from the middle is a WebM file to FFmpeg too.
    let one = dir.path().join("block.webm");
    std::fs::write(&one, &blocks[1].webm).unwrap();
    let raw = dir.path().join("block.yuv");
    let (i, o) = (one.to_str().unwrap(), raw.to_str().unwrap());
    let args = [
        "-loglevel",
        "error",
        "-i",
        i,
        "-pix_fmt",
        "yuv420p",
        "-f",
        "rawvideo",
        o,
    ];
    run_tool(Tool::Ffmpeg, &args).unwrap();
    let frame = u64::from(sl::WIDTH * sl::HEIGHT) * 3 / 2;
    assert_eq!(raw.metadata().unwrap().len(), 48 * frame);
    let decoded: Vec<_> = blocks
        .into_iter()
        .flat_map(|b| sl::decode(b.webm).unwrap())
        .collect();
    assert!(decoded.len() == 144 && decoded == expected, "same pictures");
    // The Player's sound has the film's channels and none of the data.
    let levels = comp.sound_levels(10).unwrap();
    assert!(levels[0] > 0.01 && levels[sl::CHANNEL] == 0.0, "{levels:?}");

    // Playback: DCP frame 70 (2.82 s mid-frame) shows video frame 67.
    let rgba = |i: usize| -> Vec<u8> {
        let p: &[u16] = expected[i].data();
        p.as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255])
            .collect()
    };
    let view = SignView::new(comp.clone()).unwrap();
    for (dcp_frame, frame) in [(0, 0), (70, 67), (149, 143), (3, 3)] {
        assert!(
            picture(&view, dcp_frame) == rgba(frame),
            "frame {dcp_frame}"
        );
    }

    // A trim cuts the first block: the video comes back with the next one, still in sync.
    let ctx = EditContext {
        signer: Some(&signer),
        verify: true,
        ..EditContext::default()
    };
    let edit = EditOptions {
        trim_start: 30,
        ..EditOptions::default()
    };
    let done = edit_dcp(&made.dir, 0, &dir.path().join("trimmed"), &edit, &ctx).unwrap();
    let dcp = Dcp::open(&done.dir).unwrap();
    let m = dcp.cpls[0].cpl.metadata.as_ref().unwrap();
    assert_eq!(m.sign_language.as_deref(), Some("ssp"));
    accept(&done.dir);
    let view = SignView::new(Arc::new(Composition::open(&dcp, 0).unwrap())).unwrap();
    assert!(picture(&view, 40) == rgba(67));
    assert!(view.picture(5).is_none());

    // KDMs for it keep forensic marks out of channel 15.
    film.dcp.encrypted = true;
    let opts = MakeOptions {
        overwrite: true,
        ..opts
    };
    make_dcp(&film, &opts).unwrap();
    let cpls = kdm::project_cpls(&project).unwrap();
    let source = kdm::project_source(&project, &cpls[0]).unwrap();
    let own = generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap();
    let now = Timestamp::now();
    let xml = kdm::self_kdm(&source, &own, &signer, now).unwrap().xml;
    assert!(xml.contains("#mrkflg-audio-disable-above-channel-12</"));
    let dkdm = dir.path().join("dkdm.xml");
    let xml = kdm::make_dkdm(&source, own.chain.leaf(), &signer, now).unwrap();
    std::fs::write(&dkdm, xml).unwrap();
    let again = kdm::dkdm_source(&dkdm, &own, now).unwrap();
    assert!(again.data_channels, "a DKDM remembers it");
}

#[test]
fn unsuitable_video_and_settings_are_refused() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let refused = |name: &str, change: &[(&str, &str)], why: &str| {
        let e = match SignLanguageVideo::open(&sign_video(d, name, "3", change)) {
            Ok(_) => panic!("{name} accepted"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains(why), "{name}: {e}");
        assert!(e.contains("ffmpeg -i"), "{name}: {e}");
    };
    refused("rate.webm", &[("fps=24", "fps=25")], "exactly 24 fps");
    let size = [
        ("scale=480:640", "scale=640:480"),
        ("pad=480:640", "pad=640:480"),
    ];
    refused("size.webm", &size, "this is 640×480");
    let keys = [("-g 48", "-g 60"), ("-keyint_min 48", "-keyint_min 60")];
    refused("keys.webm", &keys, "key frame every 48 frames");
    refused("bits.webm", &[("yuv420p", "yuv420p10le")], "profile 2");
    let rate = [("600k", "4M"), ("800k -bufsize 800k", "9M -crf 4")];
    refused("fast.webm", &rate, "1 Mbit/s at most");
    refused("avc.mp4", &[("libvpx-vp9", "libx264")], "must be VP9");

    // The DCP's settings.
    let good = sign_video(d, "good.webm", "2", &[]);
    let video = SignLanguageVideo::open(&good).unwrap();
    assert_eq!((video.frames(), video.seconds()), (48, 2.0));
    let mut film = film(d, 1.0);
    film.sign_language = Some(SignLanguage::new(&good));
    let make = |film: &Film| {
        let opts = MakeOptions {
            project_dir: Some(d.join("p")),
            overwrite: true,
            ..MakeOptions::default()
        };
        make_dcp(film, &opts)
    };
    let error = |change: &dyn Fn(&mut Film), why: &str| {
        let mut f = film.clone();
        change(&mut f);
        let e = format!("{:#}", make(&f).map(|_| ()).expect_err(why));
        assert!(e.contains(why), "{e}");
    };
    error(&|f| f.audio.channels = 8, "16 sound channels");
    error(&|f| f.audio.sample_rate = 96_000, "48 kHz");
    error(&|f| f.dcp.standard = kdcp_dcp::Standard::Interop, "SMPTE");
    error(
        &|f| f.sign_language.as_mut().unwrap().language = "american sign".into(),
        "language tag",
    );
    error(
        &|f| f.content[0].audio.mapping.set(0, sl::CHANNEL, 1.0),
        "mapped to channel 15",
    );
    let made = make(&film).unwrap();
    assert!(
        made.warnings.iter().any(|w| w.contains("cut off")),
        "{:?}",
        made.warnings
    );
}
