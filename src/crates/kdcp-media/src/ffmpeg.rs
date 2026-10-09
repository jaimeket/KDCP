//! FFmpeg backend (`ffmpeg-next`, dynamically linked LGPL FFmpeg).
#![allow(unsafe_code)] // only for sws_setColorspaceDetails, which ffmpeg-next doesn't wrap

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Once;

use ff::format::{Pixel, Sample};
use ff::media::Type as MediaType;
use ff::software::scaling;
use ffmpeg_next as ff;
use kdcp_core::Rational;
use kdcp_image::Rgb16Image;

use crate::{
    AudioBlock, AudioStreamInfo, Error, MediaBackend, MediaInfo, MediaSource, Result,
    StreamSelection, VideoFrame, VideoInfo,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct FfmpegBackend;

static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        let _ = ff::init();
        ff::util::log::set_level(ff::util::log::Level::Error);
    });
}

impl FfmpegBackend {
    /// [`FfmpegSource::open_fast`] as a boxed source.
    pub fn open_fast(&self, path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
        Ok(Box::new(FfmpegSource::open_fast(path, streams)?))
    }
}

impl MediaBackend for FfmpegBackend {
    fn open(&self, path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
        Ok(Box::new(FfmpegSource::open(path, streams)?))
    }
}

struct VideoState {
    stream: usize,
    decoder: ff::decoder::Video,
    time_base: f64,
    scaler: Option<(ScalerKey, scaling::Context)>,
    /// Quick colour conversion for previews (see [`FfmpegSource::open_fast`]).
    fast: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct ScalerKey {
    format: Pixel,
    width: u32,
    height: u32,
    space: ff::color::Space,
    range: ff::color::Range,
}

struct AudioState {
    stream: usize,
    decoder: ff::decoder::Audio,
    time_base: f64,
}

pub struct FfmpegSource {
    info: MediaInfo,
    input: ff::format::context::Input,
    video: Option<VideoState>,
    audio: Option<AudioState>,
    video_queue: VecDeque<VideoFrame>,
    audio_queue: VecDeque<AudioBlock>,
    /// Frames before this time are dropped (accurate seeking).
    discard_before: Option<f64>,
    eof: bool,
}

// FFmpeg contexts are only touched through `&mut self`, never shared.
#[allow(unsafe_code)]
unsafe impl Send for FfmpegSource {}

fn rational(r: ff::Rational) -> Option<Rational> {
    (r.denominator() != 0 && r.numerator() > 0)
        .then(|| Rational::new(r.numerator() as i64, r.denominator() as i64).ok())
        .flatten()
}

fn time_base(r: ff::Rational) -> f64 {
    if r.denominator() == 0 {
        0.0
    } else {
        r.numerator() as f64 / r.denominator() as f64
    }
}

impl FfmpegSource {
    pub fn open(path: &Path, select: StreamSelection) -> Result<Self> {
        Self::open_with(path, select, false)
    }

    /// Like [`open`](Self::open), but converts to RGB with swscale's fast paths (no accurate
    /// rounding): about three times faster at 4K, and visually the same. For previews; DCP
    /// encodes use [`open`](Self::open) so their output doesn't change.
    pub fn open_fast(path: &Path, select: StreamSelection) -> Result<Self> {
        Self::open_with(path, select, true)
    }

    fn open_with(path: &Path, select: StreamSelection, fast: bool) -> Result<Self> {
        init();
        let open_err = |e: ff::Error| Error::Open {
            path: path.to_path_buf(),
            message: e.to_string(),
        };
        let input = ff::format::input(path).map_err(open_err)?;

        let mut video_info = None;
        let mut video = None;
        if let Some(stream) = input.streams().best(MediaType::Video) {
            let mut ctx = ff::codec::context::Context::from_parameters(stream.parameters())
                .map_err(open_err)?;
            // libavcodec decodes on one thread unless told otherwise: let it use every core
            // (frames and slices), which matters most for 4K H.264/HEVC.
            ctx.set_threading(ff::threading::Config {
                kind: ff::threading::Type::Frame,
                count: 0,
            });
            let decoder = ctx.decoder().video().map_err(open_err)?;
            let frame_rate = rational(stream.avg_frame_rate())
                .or_else(|| rational(stream.rate()))
                .unwrap_or(Rational::integer(24));
            let sample_aspect = rational(decoder.aspect_ratio()).unwrap_or(Rational::integer(1));
            let frames = (stream.frames() > 0).then_some(stream.frames() as u64);
            video_info = Some(VideoInfo {
                codec: decoder
                    .codec()
                    .map(|c| c.name().to_string())
                    .unwrap_or_default(),
                width: decoder.width(),
                height: decoder.height(),
                frame_rate,
                sample_aspect,
                frames,
                colour_space: format!("{:?}", decoder.color_space()).to_lowercase(),
                full_range: decoder.color_range() == ff::color::Range::JPEG,
            });
            if select.video {
                video = Some(VideoState {
                    stream: stream.index(),
                    decoder,
                    time_base: time_base(stream.time_base()),
                    scaler: None,
                    fast,
                });
            }
        }

        let mut audio_info = Vec::new();
        let mut audio = None;
        for (n, stream) in input
            .streams()
            .filter(|s| s.parameters().medium() == MediaType::Audio)
            .enumerate()
        {
            let ctx = ff::codec::context::Context::from_parameters(stream.parameters())
                .map_err(open_err)?;
            let decoder = ctx.decoder().audio().map_err(open_err)?;
            audio_info.push(AudioStreamInfo {
                index: n,
                codec: decoder
                    .codec()
                    .map(|c| c.name().to_string())
                    .unwrap_or_default(),
                channels: decoder.channels(),
                sample_rate: decoder.rate(),
                layout: layout_name(decoder.channels()),
            });
            if select.audio == Some(n) {
                audio = Some(AudioState {
                    stream: stream.index(),
                    decoder,
                    time_base: time_base(stream.time_base()),
                });
            }
        }

        let duration = (input.duration() > 0)
            .then(|| input.duration() as f64 / f64::from(ff::ffi::AV_TIME_BASE));
        let info = MediaInfo {
            path: path.to_path_buf(),
            format: input.format().name().to_string(),
            duration_seconds: duration,
            video: video_info,
            audio: audio_info,
        };
        Ok(FfmpegSource {
            info,
            input,
            video,
            audio,
            video_queue: VecDeque::new(),
            audio_queue: VecDeque::new(),
            discard_before: None,
            eof: false,
        })
    }

    /// Reads one packet (or flushes at the end) and decodes what it yields into the queues.
    fn pump(&mut self) -> Result<()> {
        let packet = self.input.packets().next();
        match packet {
            Some((stream, packet)) => {
                let index = stream.index();
                if let Some(v) = self.video.as_mut().filter(|v| v.stream == index) {
                    // Decoders may reject single bad packets; skip them like ffmpeg does.
                    if v.decoder.send_packet(&packet).is_ok() {
                        self.drain_video()?;
                    }
                } else if let Some(a) = self.audio.as_mut().filter(|a| a.stream == index)
                    && a.decoder.send_packet(&packet).is_ok()
                {
                    self.drain_audio()?;
                }
            }
            None => {
                if let Some(v) = self.video.as_mut() {
                    let _ = v.decoder.send_eof();
                }
                if let Some(a) = self.audio.as_mut() {
                    let _ = a.decoder.send_eof();
                }
                self.drain_video()?;
                self.drain_audio()?;
                self.eof = true;
            }
        }
        Ok(())
    }

    fn drain_video(&mut self) -> Result<()> {
        let Some(v) = self.video.as_mut() else {
            return Ok(());
        };
        let mut frame = ff::frame::Video::empty();
        while v.decoder.receive_frame(&mut frame).is_ok() {
            let t = frame.timestamp().unwrap_or(0) as f64 * v.time_base;
            if self.discard_before.is_some_and(|d| t < d) {
                continue;
            }
            let image = to_rgb48(v, &frame)?;
            self.video_queue.push_back(VideoFrame {
                image,
                time_seconds: t,
            });
        }
        Ok(())
    }

    fn drain_audio(&mut self) -> Result<()> {
        let Some(a) = self.audio.as_mut() else {
            return Ok(());
        };
        let mut frame = ff::frame::Audio::empty();
        while a.decoder.receive_frame(&mut frame).is_ok() {
            let t = frame.timestamp().unwrap_or(0) as f64 * a.time_base;
            let samples = to_f32_interleaved(&frame)?;
            let block = AudioBlock {
                samples,
                channels: frame.channels(),
                sample_rate: frame.rate(),
                time_seconds: t,
            };
            let block = match self.discard_before {
                Some(d) => match trim_audio(block, d) {
                    Some(b) => b,
                    None => continue,
                },
                None => block,
            };
            self.audio_queue.push_back(block);
        }
        Ok(())
    }
}

impl MediaSource for FfmpegSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, seconds: f64) -> Result<()> {
        let ts = (seconds * f64::from(ff::ffi::AV_TIME_BASE)) as i64;
        self.input
            .seek(ts, ..ts)
            .map_err(|e| Error::Decode(format!("seek: {e}")))?;
        if let Some(v) = self.video.as_mut() {
            v.decoder.flush();
        }
        if let Some(a) = self.audio.as_mut() {
            a.decoder.flush();
        }
        self.video_queue.clear();
        self.audio_queue.clear();
        // Keep frames that start within half a frame of the target, so a seek to a frame
        // boundary returns that frame despite timestamp rounding.
        let half_frame = self
            .info
            .video
            .as_ref()
            .map_or(0.0, |v| 0.5 / v.frame_rate.to_f64());
        self.discard_before = Some(seconds - half_frame);
        self.eof = false;
        Ok(())
    }

    fn next_video(&mut self) -> Result<Option<VideoFrame>> {
        if self.video.is_none() {
            return Ok(None);
        }
        while self.video_queue.is_empty() && !self.eof {
            self.pump()?;
        }
        Ok(self.video_queue.pop_front())
    }

    fn next_audio(&mut self) -> Result<Option<AudioBlock>> {
        if self.audio.is_none() {
            return Ok(None);
        }
        while self.audio_queue.is_empty() && !self.eof {
            self.pump()?;
        }
        Ok(self.audio_queue.pop_front())
    }
}

/// Converts any decoded picture to full-range RGB48 with the right YUV matrix.
fn to_rgb48(v: &mut VideoState, frame: &ff::frame::Video) -> Result<Rgb16Image> {
    let (w, h) = (frame.width(), frame.height());
    let key = ScalerKey {
        format: frame.format(),
        width: w,
        height: h,
        space: frame.color_space(),
        range: frame.color_range(),
    };
    if v.scaler.as_ref().is_none_or(|(k, _)| *k != key) {
        let flags = if v.fast {
            scaling::Flags::BICUBIC
        } else {
            scaling::Flags::BICUBIC | scaling::Flags::ACCURATE_RND | scaling::Flags::FULL_CHR_H_INT
        };
        let mut ctx = scaling::Context::get(key.format, w, h, Pixel::RGB48LE, w, h, flags)
            .map_err(|e| Error::Decode(format!("scaler: {e}")))?;
        set_colourspace(&mut ctx, &key);
        v.scaler = Some((key, ctx));
    }
    let (_, scaler) = v.scaler.as_mut().expect("just created");
    let mut rgb = ff::frame::Video::empty();
    scaler
        .run(frame, &mut rgb)
        .map_err(|e| Error::Decode(format!("scale: {e}")))?;

    let stride = rgb.stride(0);
    let bytes = rgb.data(0);
    let mut data = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h as usize {
        let row = &bytes[y * stride..y * stride + w as usize * 6];
        data.extend(
            row.as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]])),
        );
    }
    Rgb16Image::from_vec(w, h, data).map_err(|e| Error::Decode(e.to_string()))
}

/// Tells swscale which YUV matrix and range the source uses; output is always full range.
/// Untagged sources follow the usual convention: HD and up is BT.709, SD is BT.601.
fn set_colourspace(ctx: &mut scaling::Context, key: &ScalerKey) {
    use ff::color::Space;
    let cs = match key.space {
        Space::BT709 => ff::ffi::SWS_CS_ITU709,
        Space::BT2020NCL | Space::BT2020CL => ff::ffi::SWS_CS_BT2020,
        Space::BT470BG | Space::SMPTE170M => ff::ffi::SWS_CS_ITU601,
        _ if key.height >= 720 => ff::ffi::SWS_CS_ITU709,
        _ => ff::ffi::SWS_CS_ITU601,
    };
    let src_full = i32::from(key.range == ff::color::Range::JPEG);
    // SAFETY: `ctx` is a live SwsContext; the coefficient tables are static in libswscale.
    unsafe {
        let coeffs = ff::ffi::sws_getCoefficients(cs);
        ff::ffi::sws_setColorspaceDetails(
            ctx.as_mut_ptr(),
            coeffs,
            src_full,
            coeffs,
            1,
            0,
            1 << 16,
            1 << 16,
        );
    }
}

fn to_f32_interleaved(frame: &ff::frame::Audio) -> Result<Vec<f32>> {
    let ch = frame.channels() as usize;
    let n = frame.samples();
    let mut out = vec![0.0f32; n * ch];
    let format = frame.format();
    let bytes_per = format.bytes();
    let read = |b: &[u8]| -> f32 {
        match format {
            Sample::U8(_) => (b[0] as f32 - 128.0) / 128.0,
            Sample::I16(_) => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
            Sample::I32(_) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            Sample::I64(_) => {
                i64::from_le_bytes(b[..8].try_into().expect("8 bytes")) as f32 / 9.223_372e18
            }
            Sample::F32(_) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Sample::F64(_) => f64::from_le_bytes(b[..8].try_into().expect("8 bytes")) as f32,
            Sample::None => 0.0,
        }
    };
    if matches!(format, Sample::None) {
        return Err(Error::Decode("audio frame without a sample format".into()));
    }
    if frame.is_planar() {
        for c in 0..ch {
            let plane = frame.data(c);
            for (i, b) in plane[..n * bytes_per].chunks_exact(bytes_per).enumerate() {
                out[i * ch + c] = read(b);
            }
        }
    } else {
        let plane = frame.data(0);
        for (o, b) in out
            .iter_mut()
            .zip(plane[..n * ch * bytes_per].chunks_exact(bytes_per))
        {
            *o = read(b);
        }
    }
    Ok(out)
}

/// Drops the part of a block before `start` seconds; `None` if all of it is earlier.
fn trim_audio(mut block: AudioBlock, start: f64) -> Option<AudioBlock> {
    let end = block.time_seconds + block.frames() as f64 / block.sample_rate as f64;
    if end <= start {
        return None;
    }
    if block.time_seconds < start {
        let skip = ((start - block.time_seconds) * block.sample_rate as f64).round() as usize;
        block
            .samples
            .drain(..skip.min(block.frames()) * block.channels as usize);
        block.time_seconds = start;
    }
    Some(block)
}

fn layout_name(channels: u16) -> String {
    match channels {
        1 => "mono".into(),
        2 => "stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} channels"),
    }
}
