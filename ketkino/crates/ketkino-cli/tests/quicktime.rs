//! Our outputs against AVFoundation, the engine behind QuickTime Player: every file we write must
//! open, be playable, last as long as written and carry its colour tags. (macOS only.)
//! DNxHR is the exception that proves the check works: macOS has no DNxHR decoder, so Apple's
//! player refuses it whatever the file looks like.

#![cfg(target_os = "macos")]

use ketkino_cli::transcode::{TranscodeJob, transcode};
use ketkino_codec::{EncoderSettings, HwPolicy, RateControl};
use ketkino_core::{CodecId, ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, MasteringDisplay, TransferFunction};
use ketkino_testkit::{avfoundation_probe, corpus_dir};

#[test]
fn quicktime_opens_what_we_write() {
    let Some(src) = Some(corpus_dir().join("gen/h264_aac.mkv")).filter(|p| p.exists()) else {
        eprintln!("SKIPPED: corpus file missing");
        return;
    };
    let dir = std::env::temp_dir().join(format!("ketkino-qt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let hdr = ColourInfo {
        primaries: ColourPrimaries::Bt2020,
        transfer: TransferFunction::Pq,
        matrix: ColourMatrix::Bt2020Ncl,
        range: ColourRange::Limited,
        mastering: Some(MasteringDisplay {
            primaries: [[13250, 34500], [7500, 3000], [34000, 16000]],
            white_point: [15635, 16450],
            max_luminance: 10_000_000,
            min_luminance: 50,
        }),
        max_cll: Some((1000, 400)),
    };
    let pcm24 = CodecId::Pcm { bits: 24, float: false, big_endian: false, signed: true };
    let vbr = RateControl::Vbr { target_kbps: 8000, max_kbps: 12000 };
    let cases: Vec<(&str, CodecId, EncoderSettings, CodecId, Option<ColourInfo>, bool, &str)> = vec![
        ("sw.mp4", CodecId::H264, EncoderSettings { bframes: 2, ..Default::default() }, CodecId::Aac, None, true, "vide:avc1 prim=ITU_R_709_2"),
        (
            "hw.mp4",
            CodecId::H264,
            EncoderSettings { rate: vbr, bframes: 2, hardware: true, ..Default::default() },
            CodecId::Aac,
            None,
            true,
            "vide:avc1 prim=ITU_R_709_2",
        ),
        ("hevc.mp4", CodecId::Hevc, EncoderSettings { rate: vbr, ..Default::default() }, CodecId::Aac, None, true, "vide:hvc1"),
        (
            "hdr10.mov",
            CodecId::Hevc,
            EncoderSettings { rate: vbr, ..Default::default() },
            CodecId::Aac,
            Some(hdr),
            true,
            "vide:hvc1 prim=ITU_R_2020 trc=SMPTE_ST_2084_PQ mdcv clli",
        ),
        ("prores.mov", CodecId::ProRes, EncoderSettings::default(), pcm24, None, true, "vide:apch"),
        ("dnxhr.mov", CodecId::Dnxhd, EncoderSettings::default(), CodecId::Aac, None, false, "vide:AVdh"),
    ];
    let mut files = Vec::new();
    for (name, vc, vs, ac, colour, _, _) in &cases {
        let dst = dir.join(name);
        let job = TranscodeJob {
            video: Some((vc.clone(), vs.clone())),
            audio: Some((ac.clone(), EncoderSettings::default())),
            max_frames: Some(48),
            hw: HwPolicy::Off,
            colour: *colour,
            ..Default::default()
        };
        transcode(&src, &dst, &job).unwrap_or_else(|e| panic!("{name}: {e}"));
        files.push(dst);
    }
    let refs: Vec<&std::path::Path> = files.iter().map(|p| p.as_path()).collect();
    let Some(lines) = avfoundation_probe(&refs) else {
        eprintln!("SKIPPED: no swiftc");
        return;
    };
    for ((name, _, _, _, _, playable, tracks), line) in cases.iter().zip(&lines) {
        eprintln!("{line}");
        assert!(line.starts_with(&format!("{name}:")), "{line}");
        assert!(line.contains(&format!("playable={playable}")), "{line}");
        assert!(line.contains("duration=2.0"), "{line}");
        assert!(line.contains(tracks), "{name}: wanted {tracks} in {line}");
    }
    for f in &files {
        std::fs::remove_file(f).unwrap();
    }
    std::fs::remove_dir(&dir).unwrap();
}
