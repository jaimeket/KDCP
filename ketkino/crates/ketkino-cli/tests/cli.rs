//! The `ketkino` binary: presets, transcode with a preset and flags, batch, errors.

use ketkino_testkit::corpus_dir;
use std::path::PathBuf;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ketkino")).args(args).output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ketkino-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn source() -> Option<PathBuf> {
    let p = corpus_dir().join("gen/h264_aac.mkv");
    p.exists().then_some(p).or_else(|| {
        eprintln!("SKIPPED: corpus missing");
        None
    })
}

fn probe(p: &std::path::Path) -> serde_json::Value {
    let o = run(&["probe", "--json", p.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn presets_are_listed_and_shown() {
    let o = run(&["presets"]);
    assert!(o.status.success());
    let t = text(&o.stdout);
    for name in ["h264-1080p-web", "prores-422hq-master", "dnxhr-hqx", "hevc-4k-hdr", "broadcast-r128"] {
        assert!(t.contains(name), "{name} missing from:\n{t}");
    }
    let o = run(&["presets", "--show", "prores-proxy"]);
    assert!(text(&o.stdout).contains("codec = \"prores\""));
    assert_eq!(run(&["presets", "--show", "nope"]).status.code(), Some(1));
}

#[test]
fn a_preset_and_flags_make_the_file_they_describe() {
    let Some(src) = source() else { return };
    let d = scratch("t");
    let out = d.join("o.mov");
    let o = run(&["transcode", src.to_str().unwrap(), out.to_str().unwrap(), "--preset", "prores-proxy", "--size", "640x360", "--frames", "12", "--quiet"]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    assert!(text(&o.stdout).contains("12 video frames"), "{}", text(&o.stdout));
    let j = probe(&out);
    let v = j["streams"].as_array().unwrap().iter().find(|s| s["codec_type"] == "video").unwrap();
    assert_eq!((v["codec_name"].as_str(), v["width"].as_i64(), v["height"].as_i64()), (Some("prores"), Some(640), Some(360)));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn filters_from_the_command_line() {
    let Some(src) = source() else { return };
    let d = scratch("f");
    let out = d.join("o.mov");
    let o = run(&[
        "transcode",
        src.to_str().unwrap(),
        out.to_str().unwrap(),
        "--vcodec",
        "prores",
        "--profile",
        "proxy",
        "--acodec",
        "pcm16",
        "--crop",
        "0,0,640,360",
        "--ac",
        "1",
        "--ar",
        "44100",
        "--fps",
        "12",
        "--frames",
        "6",
        "--burnin",
        "{tc}",
        "--quiet",
    ]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    let j = probe(&out);
    let s = j["streams"].as_array().unwrap();
    let v = s.iter().find(|s| s["codec_type"] == "video").unwrap();
    let a = s.iter().find(|s| s["codec_type"] == "audio").unwrap();
    assert_eq!((v["width"].as_i64(), v["height"].as_i64()), (Some(640), Some(360)));
    assert_eq!((a["channels"].as_i64(), a["sample_rate"].as_str().and_then(|s| s.parse::<i64>().ok())), (Some(1), Some(44100)));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn batch_makes_every_input_with_every_preset() {
    let Some(src) = source() else { return };
    let d = scratch("b");
    let o = run(&["batch", "--out", d.to_str().unwrap(), "--preset", "prores-proxy", "--preset", "h264-720p-web", "--frames", "8", src.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    assert!(text(&o.stdout).contains("2 jobs: 2 done"), "{}", text(&o.stdout));
    assert!(d.join("h264_aac_prores-proxy.mov").exists() && d.join("h264_aac_h264-720p-web.mp4").exists());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn mistakes_are_reported_not_ignored() {
    let o = run(&["transcode", "a.mp4", "b.mp4", "--preset", "nope"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o.stderr).contains("no preset called"), "{}", text(&o.stderr));
    let o = run(&["transcode", "a.mp4", "b.mp4", "--size", "big"]);
    assert_eq!(o.status.code(), Some(2));
    let o = run(&["transcode", "a.mp4", "b.mp4", "--frobnicate"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o.stderr).contains("unknown option"));
    let o = run(&["transcode", "/definitely/not/here.mp4", "/tmp/never.mp4"]);
    assert_eq!(o.status.code(), Some(1));
}
