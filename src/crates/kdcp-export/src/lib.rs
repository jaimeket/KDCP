//! DCP → screener file (plan Phase 7 "Export"): decodes a composition with the Player's
//! pipeline and encodes it with Ketkino.
//!
//! MP4 is H.264 (Apple's hardware encoder, or Ketkino's software one when the hardware refuses)
//! with AAC; ProRes is ProRes 422 HQ with 24-bit PCM in a QuickTime MOV.

use std::collections::VecDeque;
use std::path::Path;

use kdcp_j2k::{J2kDecoder, OpenJpeg};
use kdcp_playback::{Composition, Display, DisplayConverter, downmix};
use ketkino_codec::{
    AudioSpec, Encoder, EncoderSettings, Frame, InputFormat, RateControl, StreamSpec, VideoSpec,
    convert_samples, open_encoder,
};
use ketkino_core::{
    AudioFrame, ChannelLayout, CodecId, ColourInfo, Packet, PixelFormat, Rational, SampleFormat,
    Timestamp, VideoFrame,
};
use ketkino_format::{ContainerKind, MuxOptions, Muxer, create_muxer};
use ketkino_scale::ConvertOptions;
use rayon::prelude::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Playback(#[from] kdcp_playback::Error),
    #[error("{0}")]
    Media(#[from] ketkino_core::Error),
    #[error("{0}")]
    Other(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// H.264 (hardware) + AAC in an MP4.
    Mp4,
    /// ProRes 422 HQ + 24-bit PCM in a QuickTime MOV.
    ProRes,
}

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub format: Format,
    /// Decode at half resolution (JPEG2000 `reduce`), e.g. 2K → 999×540.
    pub half_size: bool,
    pub burn_subtitles: bool,
    /// Video bitrate for MP4, in Mbit/s.
    pub mbps: u32,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            format: Format::Mp4,
            half_size: false,
            burn_subtitles: true,
            mbps: 12,
        }
    }
}

/// Packets waiting for the muxer. It starts at the first packet and needs every stream's final
/// parameters, which an encoder only has once it has produced something.
struct Writer {
    path: std::path::PathBuf,
    kind: ContainerKind,
    muxer: Option<Box<dyn Muxer>>,
    /// Per lane: the muxer's stream index.
    streams: Vec<usize>,
    queues: Vec<VecDeque<Packet>>,
    seen_first: Vec<bool>,
    done: Vec<bool>,
}

impl Writer {
    fn new(path: &Path, kind: ContainerKind, lanes: usize) -> Self {
        Writer {
            path: path.to_path_buf(),
            kind,
            muxer: None,
            streams: Vec::new(),
            queues: vec![VecDeque::new(); lanes],
            seen_first: vec![false; lanes],
            done: vec![false; lanes],
        }
    }

    fn push(&mut self, lane: usize, packet: Packet, encoders: &[Box<dyn Encoder>]) -> Result<()> {
        self.seen_first[lane] = true;
        self.queues[lane].push_back(packet);
        self.release(encoders)
    }

    fn finish_lane(&mut self, lane: usize, encoders: &[Box<dyn Encoder>]) -> Result<()> {
        self.done[lane] = true;
        self.release(encoders)
    }

    /// Writes packets in decode-time order: the earliest queued one, once no lane that is still
    /// running could produce an earlier one.
    fn release(&mut self, encoders: &[Box<dyn Encoder>]) -> Result<()> {
        if self.muxer.is_none() {
            if !(0..self.queues.len()).all(|l| self.seen_first[l] || self.done[l]) {
                return Ok(());
            }
            let mut m = create_muxer(
                &self.path,
                self.kind,
                MuxOptions {
                    faststart: true,
                    metadata: Vec::new(),
                },
            )?;
            for (lane, enc) in encoders.iter().enumerate() {
                if self.seen_first[lane] {
                    let params = enc.params();
                    self.streams.push(m.add_stream(&params)?);
                } else {
                    self.streams.push(usize::MAX);
                }
            }
            self.muxer = Some(m);
        }
        loop {
            let waiting =
                (0..self.queues.len()).any(|l| !self.done[l] && self.queues[l].is_empty());
            if waiting {
                return Ok(());
            }
            let next = (0..self.queues.len())
                .filter_map(|l| {
                    self.queues[l]
                        .front()
                        .map(|p| (l, p.dts.or(p.pts).map_or(0.0, |t| t.seconds())))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((lane, _)) = next else { return Ok(()) };
            let mut packet = self.queues[lane].pop_front().expect("front exists");
            packet.stream = self.streams[lane];
            self.muxer
                .as_mut()
                .expect("started")
                .write_packet(&packet)?;
        }
    }

    fn close(mut self, encoders: &[Box<dyn Encoder>]) -> Result<()> {
        let mut m = self
            .muxer
            .take()
            .ok_or_else(|| Error::Other("nothing was encoded".into()))?;
        for (lane, enc) in encoders.iter().enumerate() {
            if let (Some(d), true) = (enc.params().info.duration, self.streams[lane] != usize::MAX)
            {
                m.set_duration(self.streams[lane], d)?;
            }
        }
        m.finish()?;
        Ok(())
    }
}

fn drain(enc: &mut Box<dyn Encoder>) -> Result<Vec<Packet>> {
    let mut out = Vec::new();
    while let Some(p) = enc.receive()? {
        out.push(p);
    }
    Ok(out)
}

fn rgba_frame(rgba: Vec<u8>, w: usize, h: usize) -> VideoFrame {
    let mut f = VideoFrame::alloc(
        w as u32,
        h as u32,
        PixelFormat::Rgba8,
        ColourInfo::BT709_LIMITED,
    );
    if let ketkino_core::FrameData::Cpu(planes) = &mut f.data {
        planes.0[0].data = rgba;
        planes.0[0].stride = w * 4;
    }
    f
}

fn open_video(opts: &ExportOptions, spec: &VideoSpec) -> Result<Box<dyn Encoder>> {
    Ok(match opts.format {
        Format::Mp4 => {
            let settings = EncoderSettings {
                rate: RateControl::Cbr {
                    kbps: opts.mbps * 1000,
                },
                gop: spec.frame_rate.num as u32 * 2,
                hardware: true,
                ..EncoderSettings::default()
            };
            match open_encoder(&CodecId::H264, &StreamSpec::Video(spec.clone()), &settings) {
                Ok(e) => e,
                Err(e) => {
                    tracing::info!("hardware H.264 unavailable ({e}); using the software encoder");
                    let soft = EncoderSettings {
                        hardware: false,
                        ..settings
                    };
                    open_encoder(&CodecId::H264, &StreamSpec::Video(spec.clone()), &soft)?
                }
            }
        }
        Format::ProRes => {
            let settings = EncoderSettings {
                profile: Some("hq".into()),
                ..EncoderSettings::default()
            };
            open_encoder(
                &CodecId::ProRes,
                &StreamSpec::Video(spec.clone()),
                &settings,
            )?
        }
    })
}

/// Exports `comp` to `path`. `progress(done, total)` counts frames; `cancel()` is polled
/// between batches.
pub fn export(
    comp: &Composition,
    path: &Path,
    opts: &ExportOptions,
    progress: &(dyn Fn(u64, u64) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    let reduce = u8::from(opts.half_size);
    let (w, h) = (
        (comp.width >> reduce) as usize & !1,
        (comp.height >> reduce) as usize & !1,
    );
    let fps = comp.fps as i64;
    let rate = comp.sample_rate;

    let spec = VideoSpec {
        width: w as u32,
        height: h as u32,
        frame_rate: Rational::new(fps, 1),
        sar: Rational::new(1, 1),
        colour: ColourInfo::BT709_LIMITED,
    };
    let mut encoders: Vec<Box<dyn Encoder>> = vec![open_video(opts, &spec)?];
    let InputFormat::Video(pix) = encoders[0].input() else {
        return Err(Error::Other("the video encoder takes no pictures".into()));
    };
    // Audio: stereo downmix at the DCP's rate.
    let mut audio_in = None;
    if comp.has_sound() {
        let (codec, settings) = match opts.format {
            Format::Mp4 => (
                CodecId::Aac,
                EncoderSettings {
                    rate: RateControl::Cbr { kbps: 192 },
                    ..EncoderSettings::default()
                },
            ),
            Format::ProRes => (
                CodecId::Pcm {
                    bits: 24,
                    float: false,
                    big_endian: false,
                    signed: true,
                },
                EncoderSettings::default(),
            ),
        };
        let enc = open_encoder(
            &codec,
            &StreamSpec::Audio(AudioSpec {
                sample_rate: rate,
                channels: 2,
            }),
            &settings,
        )?;
        let InputFormat::Audio(fmt) = enc.input() else {
            return Err(Error::Other("the audio encoder takes no sound".into()));
        };
        audio_in = Some(fmt);
        encoders.push(enc);
    }
    let kind = match opts.format {
        Format::Mp4 => ContainerKind::Mp4,
        Format::ProRes => ContainerKind::Mov,
    };
    let mut out = Writer::new(path, kind, encoders.len());
    let memory = kdcp_core::memory::MemoryGuard::start();
    let result = run(
        comp,
        opts,
        &mut encoders,
        &mut out,
        pix,
        audio_in,
        (w, h),
        reduce,
        progress,
        &|| cancel() || memory.tripped().is_some(),
    );
    let result = match memory.tripped() {
        Some(why) if result.is_err() => Err(Error::Other(why.into())),
        _ => result,
    };
    match result {
        Ok(()) => out.close(&encoders),
        Err(e) => {
            drop(out);
            let _ = std::fs::remove_file(path);
            Err(e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    comp: &Composition,
    opts: &ExportOptions,
    encoders: &mut [Box<dyn Encoder>],
    out: &mut Writer,
    pix: PixelFormat,
    audio_in: Option<SampleFormat>,
    (w, h): (usize, usize),
    reduce: u8,
    progress: &(dyn Fn(u64, u64) + Sync),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    let total = comp.frames;
    let converter = DisplayConverter::new(Display::Rec709);
    let subs = if opts.burn_subtitles {
        comp.subtitles()
    } else {
        Default::default()
    };
    let decoder = OpenJpeg;
    let conv = ConvertOptions {
        format: pix,
        ..ConvertOptions::default()
    };
    let mut audio_written: i64 = 0;
    const BATCH: u64 = 16;
    let mut start = 0;
    while start < total {
        if cancel() {
            return Err(Error::Cancelled);
        }
        let end = (start + BATCH).min(total);
        let decoded: Vec<Result<VideoFrame>> = (start..end)
            .into_par_iter()
            .map(|n| {
                let cs = comp.picture_frame(n)?;
                let xyz = decoder
                    .decode(&cs, reduce)
                    .map_err(|e| Error::Other(format!("frame {n}: {e}")))?;
                let (fw, fh) = (xyz.width() as usize, xyz.height() as usize);
                let mut rgba = converter.convert(&xyz);
                let t = n as f64 / comp.fps as f64;
                let active: Vec<_> = subs
                    .entries
                    .iter()
                    .filter(|e| e.start <= t && t < e.end)
                    .flat_map(|e| e.lines.iter().cloned())
                    .collect();
                if !active.is_empty() {
                    kdcp_subs::Burner::default().burn_rgba8(&mut rgba, fw, fh, &active);
                }
                // Crop to the even size the encoder was opened with.
                if fw != w || fh != h {
                    let mut cropped = Vec::with_capacity(w * h * 4);
                    for row in rgba.chunks(fw * 4).take(h) {
                        cropped.extend_from_slice(&row[..w * 4]);
                    }
                    rgba = cropped;
                }
                Ok(ketkino_scale::convert(&rgba_frame(rgba, w, h), &conv)?)
            })
            .collect();
        for (i, yuv) in decoded.into_iter().enumerate() {
            let n = start + i as u64;
            let mut yuv = yuv?;
            yuv.colour = ColourInfo::BT709_LIMITED;
            encoders[0].send(Some(&Frame::Video(yuv)))?;
            for p in drain(&mut encoders[0])? {
                out.push(0, p, encoders)?;
            }
            if let Some(fmt) = audio_in
                && let Some(samples) = comp.sound_frame(n)?
            {
                let stereo = downmix(&samples, comp.channels as usize, 2);
                let count = stereo.len() / 2;
                let data: Vec<u8> = stereo.iter().flat_map(|s| s.to_le_bytes()).collect();
                let tb = Rational::new(1, comp.sample_rate as i64);
                let frame = AudioFrame {
                    format: SampleFormat::F32,
                    layout: ChannelLayout::Stereo,
                    sample_rate: comp.sample_rate,
                    samples: count,
                    pts: Some(Timestamp::new(audio_written, tb)),
                    data,
                };
                audio_written += count as i64;
                encoders[1].send(Some(&Frame::Audio(convert_samples(&frame, fmt))))?;
                for p in drain(&mut encoders[1])? {
                    out.push(1, p, encoders)?;
                }
            }
        }
        start = end;
        progress(start, total);
    }
    for lane in 0..encoders.len() {
        encoders[lane].send(None)?;
        for p in drain(&mut encoders[lane])? {
            out.push(lane, p, encoders)?;
        }
        out.finish_lane(lane, encoders)?;
    }
    Ok(())
}
