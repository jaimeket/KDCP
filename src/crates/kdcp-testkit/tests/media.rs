//! kdcp-media against real FFmpeg-encoded clips, through Ketkino.

/// The decoders under test.
fn backends() -> [(&'static str, &'static dyn MediaBackend); 1] {
    [("ketkino", &KetkinoBackend)]
}

use kdcp_core::Rational;
use kdcp_media::{KetkinoBackend, MediaBackend, StreamSelection};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, require};

#[test]
fn probes_and_decodes_every_frame_and_sample() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = generate_clip(dir.path(), "bars.mov", &ClipSpec::default()).unwrap();
    for (name, backend) in backends() {
        let mut src = backend.open(&clip, StreamSelection::default()).unwrap();

        let info = src.info().clone();
        let v = info.video.as_ref().unwrap();
        assert_eq!((v.width, v.height), (1920, 1080));
        assert_eq!(v.frame_rate, Rational::integer(25));
        assert_eq!(v.colour_space, "bt709");
        assert!(!v.full_range);
        assert_eq!(info.audio.len(), 1);
        assert_eq!(
            (info.audio[0].channels, info.audio[0].sample_rate),
            (2, 48_000)
        );

        let mut frames = 0;
        let mut last_t = -1.0;
        while let Some(f) = src.next_video().unwrap() {
            assert!(f.time_seconds > last_t, "frames in order");
            last_t = f.time_seconds;
            frames += 1;
        }
        assert_eq!(frames, 50);

        let mut samples = 0;
        let mut peak = 0.0f32;
        while let Some(a) = src.next_audio().unwrap() {
            samples += a.frames();
            peak = a.samples.iter().fold(peak, |m, s| m.max(s.abs()));
        }
        assert_eq!(samples, 96_000, "{name}");
        assert!(peak > 0.1, "{name}: tones are present");
    }
}

#[test]
fn limited_range_bt709_colour_is_decoded_exactly() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let spec = ClipSpec {
        source: "color=c=0xC08040".into(),
        seconds: 0.2,
        audio_channels: None,
        ..ClipSpec::default()
    };
    let clip = generate_clip(dir.path(), "colour.mov", &spec).unwrap();
    for (name, backend) in backends() {
        let mut src = backend
            .open(
                &clip,
                StreamSelection {
                    video: true,
                    audio: None,
                },
            )
            .unwrap();
        let frame = src.next_video().unwrap().unwrap();
        let px = frame.image.pixel(960, 540);
        let expected = [0xC0u16 * 257, 0x80 * 257, 0x40 * 257];
        for (got, want) in px.iter().zip(expected) {
            // ±3 8-bit codes covers 8-bit YUV rounding; a wrong matrix or range is far worse.
            assert!(
                got.abs_diff(want) <= 3 * 257,
                "{name}: got {px:?}, want {expected:?}"
            );
        }
    }
}

#[test]
fn seek_lands_on_the_requested_frame() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let spec = ClipSpec {
        seconds: 4.0,
        ..ClipSpec::default()
    };
    let clip = generate_clip(dir.path(), "seek.mov", &spec).unwrap();
    for (name, backend) in backends() {
        let mut src = backend.open(&clip, StreamSelection::default()).unwrap();
        src.seek(2.48).unwrap(); // frame 62 at 25 fps
        let f = src.next_video().unwrap().unwrap();
        assert!(
            (f.time_seconds - 2.48).abs() < 1e-6,
            "{name}: {}",
            f.time_seconds
        );
        let a = src.next_audio().unwrap().unwrap();
        assert!(
            (a.time_seconds - 2.48).abs() < 0.021,
            "{name}: audio {}",
            a.time_seconds
        );
    }
}

/// The sound pass opens a movie's audio alone and seeks to the trim point. With MP3 (frames
/// borrow bit-reservoir data from earlier frames) that once gave no audio at all after the seek,
/// and a half-frame early start for every codec (GPUa.md round 3). Audio must match FFmpeg's
/// decode from exactly the target time.
#[test]
fn mp3_audio_after_a_seek_matches_ffmpeg_from_the_exact_time() {
    let Some(ffmpeg) = require(Tool::Ffmpeg) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("mp3.mov");
    let audio = "aevalsrc=0.5*sin(2*PI*220*t)+0.6*(random(0)-0.5)*lt(mod(t\\,0.3)\\,0.01)\
                 |0.5*sin(2*PI*330*t)+0.6*(random(1)-0.5)*lt(mod(t+0.13\\,0.41)\\,0.008)\
                 :s=44100:d=5";
    let status = std::process::Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("testsrc2=size=320x240:rate=24:duration=5")
        .args(["-f", "lavfi", "-i", audio])
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "192k",
        ])
        .arg(&clip)
        .status()
        .unwrap();
    assert!(status.success());
    let reference = std::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            "2",
            "-t",
            "2",
            "-i",
        ])
        .arg(&clip)
        .args(["-map", "0:a", "-f", "f32le", "-"])
        .output()
        .unwrap()
        .stdout;
    let theirs: Vec<f32> = reference
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    assert!(theirs.len() > 100_000, "ffmpeg reference too short");

    for (name, backend) in backends() {
        let sel = StreamSelection {
            video: false,
            audio: Some(0),
        };
        let mut src = backend.open(&clip, sel).unwrap();
        src.seek(2.0).unwrap();
        let mut ours: Vec<f32> = Vec::new();
        let mut first = None;
        while ours.len() < theirs.len() {
            let Some(b) = src.next_audio().unwrap() else {
                break;
            };
            first.get_or_insert(b.time_seconds);
            ours.extend_from_slice(&b.samples);
        }
        assert!(
            (first.unwrap() - 2.0).abs() < 1e-6,
            "{name}: audio starts at {first:?}"
        );
        assert!(ours.len() >= theirs.len(), "{name}: audio ends early");
        let (mut err, mut sig) = (0f64, 0f64);
        for (a, b) in ours.iter().zip(&theirs) {
            err += ((a - b) as f64).powi(2);
            sig += (*b as f64).powi(2);
        }
        let snr = 10.0 * (sig / err.max(1e-30)).log10();
        assert!(snr > 90.0, "{name}: SNR {snr:.1} dB against FFmpeg");
    }
}
