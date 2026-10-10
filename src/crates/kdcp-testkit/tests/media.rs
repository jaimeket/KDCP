//! kdcp-media against real FFmpeg-encoded clips, through both backends (same expectations).

/// Both decoders, each of which must pass every test below.
fn backends() -> [(&'static str, &'static dyn MediaBackend); 2] {
    [("ffmpeg", &FfmpegBackend), ("ketkino", &KetkinoBackend)]
}

use kdcp_core::Rational;
use kdcp_media::{FfmpegBackend, KetkinoBackend, MediaBackend, StreamSelection};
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
