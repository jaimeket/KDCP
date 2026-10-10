//! Test sources made in the test itself: moving squares and a sine, so nothing depends on a
//! corpus and the content is known.
#![allow(dead_code)]

use ketkino_codec::{AudioSpec, DecoderOptions, EncoderSettings, Frame, InputFormat, MediaReader, RateControl, StreamSpec, VideoSpec, open_encoder};
use ketkino_core::{AudioFrame, ChannelLayout, CodecId, ColourInfo, FrameData, Rational, SampleFormat, StreamKind, Timestamp, VideoFrame};
use ketkino_format::{ContainerKind, MuxOptions, create_muxer};
use std::path::{Path, PathBuf};

pub struct Source {
    pub frames: u32,
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    pub audio_seconds: f64,
    pub sample_rate: u32,
    pub audio_amp: f32,
    pub timecode: Option<&'static str>,
    pub colour: ColourInfo,
    /// Make the picture with the hardware HEVC encoder (for long, large sources).
    pub hevc: bool,
}

impl Default for Source {
    fn default() -> Self {
        Source {
            frames: 50,
            width: 320,
            height: 180,
            fps: Rational::new(25, 1),
            audio_seconds: 2.0,
            sample_rate: 48000,
            audio_amp: 0.5,
            timecode: None,
            colour: ColourInfo::BT709_LIMITED,
            hevc: false,
        }
    }
}

fn test_dir() -> PathBuf {
    let name = std::thread::current().name().unwrap_or("t").replace("::", "_");
    std::env::temp_dir().join(format!("ketkino-pipe-{}", std::process::id())).join(name)
}

/// A path in this test's own folder (made on first use).
pub fn scratch(name: &str) -> PathBuf {
    let d = test_dir();
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

/// Removes the test's folder when the test ends, pass or fail.
pub struct Guard;

pub fn guard() -> Guard {
    Guard
}

impl Drop for Guard {
    fn drop(&mut self) {
        let d = test_dir();
        let _ = std::fs::remove_dir_all(&d);
        if let Some(parent) = d.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

/// Frame `i`: a grey picture with a white square whose place says which frame it is.
fn picture(s: &Source, i: u32, fmt: ketkino_core::PixelFormat) -> VideoFrame {
    let mut f = VideoFrame::alloc(s.width, s.height, fmt, s.colour);
    let FrameData::Cpu(p) = &mut f.data else { unreachable!() };
    p.0[0].data.fill(90);
    for pl in p.0.iter_mut().skip(1) {
        pl.data.fill(128);
    }
    let x0 = ((i * 8) % (s.width - 16)) as usize;
    let stride = p.0[0].stride;
    for y in 0..16usize {
        for x in 0..16usize {
            p.0[0].data[(y + 20) * stride + x0 + x] = 220;
        }
    }
    f
}

/// The luma at `(x, y)` as an 8-bit value, whatever the format.
pub fn luma_at(f: &VideoFrame, x: usize, y: usize) -> u32 {
    let p = &f.cpu_planes().unwrap().0[0];
    if f.format.bytes_per_sample() == 2 {
        let o = y * p.stride + x * 2;
        (u16::from_le_bytes([p.data[o], p.data[o + 1]]) >> (f.format.bit_depth() - 8)) as u32
    } else {
        p.data[y * p.stride + x] as u32
    }
}

/// Which frame a picture is, from where its square is (see [`picture`]), modulo the wrap.
pub fn square_x(f: &VideoFrame) -> usize {
    (0..f.width as usize).find(|x| luma_at(f, *x, 25) > 160).unwrap_or(usize::MAX)
}

pub fn make(path: &Path, s: &Source, with_audio: bool) {
    let spec = VideoSpec { width: s.width, height: s.height, frame_rate: s.fps, sar: Rational::new(1, 1), colour: s.colour };
    let (codec, settings) = if s.hevc {
        (CodecId::Hevc, EncoderSettings { rate: RateControl::Cbr { kbps: 12000 }, gop: 48, ..Default::default() })
    } else {
        (CodecId::H264, EncoderSettings { rate: RateControl::Quality(10.0), gop: 12, bframes: 0, ..Default::default() })
    };
    let mut venc = open_encoder(&codec, &StreamSpec::Video(spec), &settings).unwrap();
    let InputFormat::Video(fmt) = venc.input() else { panic!() };
    let mut vpackets = Vec::new();
    for i in 0..s.frames {
        let mut f = picture(s, i, fmt);
        f.pts = Some(Timestamp::new(i as i64, s.fps.recip()));
        venc.send(Some(&Frame::Video(f))).unwrap();
        while let Some(p) = venc.receive().unwrap() {
            vpackets.push(p);
        }
    }
    venc.send(None).unwrap();
    while let Some(p) = venc.receive().unwrap() {
        vpackets.push(p);
    }
    let mut vparams = venc.params();
    vparams.info.start_timecode = s.timecode.map(String::from);

    let mut apackets = Vec::new();
    let mut aparams = None;
    if with_audio {
        let mut aenc = open_encoder(
            &CodecId::Pcm { bits: 16, float: false, big_endian: false, signed: true },
            &StreamSpec::Audio(AudioSpec { sample_rate: s.sample_rate, channels: 2 }),
            &EncoderSettings::default(),
        )
        .unwrap();
        let InputFormat::Audio(afmt) = aenc.input() else { panic!() };
        assert_eq!(afmt, SampleFormat::S16);
        let total = (s.audio_seconds * s.sample_rate as f64) as usize;
        let mut n = 0;
        while n < total {
            let len = 1024.min(total - n);
            let mut data = Vec::with_capacity(len * 4);
            for i in n..n + len {
                let t = i as f64 / s.sample_rate as f64;
                for hz in [440.0, 660.0] {
                    let v = (s.audio_amp as f64 * (2.0 * std::f64::consts::PI * hz * t).sin() * 32767.0) as i16;
                    data.extend_from_slice(&v.to_le_bytes());
                }
            }
            let a = AudioFrame {
                format: SampleFormat::S16,
                layout: ChannelLayout::Stereo,
                sample_rate: s.sample_rate,
                samples: len,
                pts: Some(Timestamp::new(n as i64, Rational::new(1, s.sample_rate as i64))),
                data,
            };
            aenc.send(Some(&Frame::Audio(a))).unwrap();
            while let Some(p) = aenc.receive().unwrap() {
                apackets.push(p);
            }
            n += len;
        }
        aenc.send(None).unwrap();
        while let Some(p) = aenc.receive().unwrap() {
            apackets.push(p);
        }
        aparams = Some(aenc.params());
    }

    let mut m = create_muxer(path, ContainerKind::Mp4, MuxOptions::default()).unwrap();
    let vi = m.add_stream(&vparams).unwrap();
    let ai = aparams.as_ref().map(|p| m.add_stream(p).unwrap());
    let mut all: Vec<(f64, usize, ketkino_core::Packet)> = Vec::new();
    all.extend(vpackets.into_iter().map(|p| (p.dts.or(p.pts).unwrap().seconds(), vi, p)));
    if let Some(ai) = ai {
        all.extend(apackets.into_iter().map(|p| (p.dts.or(p.pts).unwrap().seconds(), ai, p)));
    }
    all.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    for (_, idx, mut p) in all {
        p.stream = idx;
        m.write_packet(&p).unwrap();
    }
    m.set_duration(vi, vparams.info.duration.unwrap_or(Timestamp::new(s.frames as i64, s.fps.recip()))).unwrap();
    m.finish().unwrap();
}

pub fn info(path: &Path) -> ketkino_format::MediaInfo {
    ketkino_format::open_path(path).unwrap().info().clone()
}

pub fn video_frames(path: &Path) -> Vec<VideoFrame> {
    let demux = ketkino_format::open_path(path).unwrap();
    let vs = demux.info().streams.iter().find(|s| s.kind == StreamKind::Video).unwrap().index;
    let mut r = MediaReader::new(demux, &[vs], DecoderOptions::default()).unwrap();
    let mut out = Vec::new();
    while let Some(Frame::Video(f)) = r.next_frame(vs).unwrap() {
        out.push(f.to_cpu().unwrap());
    }
    out
}

/// All of the first audio stream, as interleaved f32.
pub fn audio_samples(path: &Path) -> (Vec<f32>, u32, u16) {
    let demux = ketkino_format::open_path(path).unwrap();
    let a = demux.info().streams.iter().find(|s| s.kind == StreamKind::Audio).unwrap().clone();
    let mut r = MediaReader::new(demux, &[a.index], DecoderOptions::default()).unwrap();
    let mut out = Vec::new();
    while let Some(Frame::Audio(f)) = r.next_frame(a.index).unwrap() {
        let f = ketkino_codec::convert_samples(&f, SampleFormat::F32);
        out.extend(f.data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
    }
    let ai = a.audio.unwrap();
    (out, ai.sample_rate, ai.channels)
}

pub fn video_seconds(info: &ketkino_format::MediaInfo) -> f64 {
    info.streams.iter().find(|s| s.kind == StreamKind::Video).and_then(|s| s.duration).map_or(0.0, |d| d.seconds())
}

pub fn audio_seconds(info: &ketkino_format::MediaInfo) -> f64 {
    info.streams.iter().find(|s| s.kind == StreamKind::Audio).and_then(|s| s.duration).map_or(0.0, |d| d.seconds())
}

pub fn prores(profile: &str) -> (CodecId, EncoderSettings) {
    (CodecId::ProRes, EncoderSettings { profile: Some(profile.into()), ..Default::default() })
}

pub fn pcm16() -> (CodecId, EncoderSettings) {
    (CodecId::Pcm { bits: 16, float: false, big_endian: false, signed: true }, EncoderSettings::default())
}

pub fn h264(crf: f32) -> (CodecId, EncoderSettings) {
    (CodecId::H264, EncoderSettings { rate: RateControl::Quality(crf), gop: 12, ..Default::default() })
}
