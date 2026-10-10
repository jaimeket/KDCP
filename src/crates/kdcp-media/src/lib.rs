//! Media decoding behind the [`MediaSource`] trait (plan §5.3).
//!
//! [`FfmpegBackend`] handles video files and audio; [`ImageSequenceBackend`] handles folders of
//! numbered stills. Everything downstream sees full-range 16-bit R'G'B' frames and f32 audio,
//! so a future pure-Rust backend can replace FFmpeg without touching the pipeline.

mod ffmpeg;
mod ketkino;
mod sequence;

use std::path::{Path, PathBuf};

use kdcp_core::Rational;
use kdcp_image::Rgb16Image;

pub use ffmpeg::FfmpegBackend;
pub use ketkino::KetkinoBackend;
pub use sequence::{IMAGE_EXTENSIONS, ImageSequenceBackend, load_image};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {message}")]
    Open { path: PathBuf, message: String },
    #[error("decoding failed: {0}")]
    Decode(String),
    #[error("image sequence: {0}")]
    Sequence(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What the examine job learns about a file.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub path: PathBuf,
    pub format: String,
    pub duration_seconds: Option<f64>,
    pub video: Option<VideoInfo>,
    pub audio: Vec<AudioStreamInfo>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: Rational,
    /// Sample (pixel) aspect ratio; 1/1 for square pixels.
    pub sample_aspect: Rational,
    /// Frame count if the container states it.
    pub frames: Option<u64>,
    /// YUV matrix tag as FFmpeg names it (e.g. "bt709"), for the Video tab's preset guess.
    pub colour_space: String,
    pub full_range: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioStreamInfo {
    /// Index among the file's audio streams (0 = first audio stream).
    pub index: usize,
    pub codec: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub layout: String,
}

/// One decoded picture: full-range R'G'B' 16-bit, with its presentation time.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    pub image: Rgb16Image,
    pub time_seconds: f64,
}

/// Decoded audio: interleaved f32 at the stream's native rate and channel count.
#[derive(Clone, Debug)]
pub struct AudioBlock {
    pub samples: Vec<f32>,
    pub channels: u16,
    pub sample_rate: u32,
    pub time_seconds: f64,
}

impl AudioBlock {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1) as usize
    }
}

/// Which streams to decode. Turning off what you don't need saves a lot of work, e.g. the
/// audio analysis pass skips video entirely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSelection {
    pub video: bool,
    /// Index among the audio streams, or `None` for no audio.
    pub audio: Option<usize>,
}

impl Default for StreamSelection {
    fn default() -> Self {
        StreamSelection {
            video: true,
            audio: Some(0),
        }
    }
}

pub trait MediaSource: Send {
    fn info(&self) -> &MediaInfo;

    /// Seeks so the next frames returned start at (or just after) `seconds`.
    fn seek(&mut self, seconds: f64) -> Result<()>;

    /// The next video frame in presentation order, or `None` at the end.
    fn next_video(&mut self) -> Result<Option<VideoFrame>>;

    /// The next block of audio, or `None` at the end.
    fn next_audio(&mut self) -> Result<Option<AudioBlock>>;

    /// Decodes the next video frame without converting it; false at the end. Cheaper than
    /// [`next_video`](Self::next_video) for frames that will not be looked at.
    fn skip_video(&mut self) -> Result<bool> {
        Ok(self.next_video()?.is_some())
    }

    /// The next video frame with `req.region` cut out and scaled to `req.size`: what a preview
    /// needs. Decoders that can scale while converting (Ketkino, on the GPU where there is one)
    /// skip making the full-size RGB image; the default makes it and resizes.
    fn next_video_fitted(&mut self, req: FitRequest) -> Result<Option<VideoFrame>> {
        let Some(f) = self.next_video()? else {
            return Ok(None);
        };
        let image =
            kdcp_image::resize::resize_u16_region(&f.image, req.region, req.size.0, req.size.1)
                .map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Some(VideoFrame {
            image,
            time_seconds: f.time_seconds,
        }))
    }
}

/// A part of the source picture, and the size to scale it to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FitRequest {
    /// `(left, top, width, height)` in source pixels.
    pub region: (u32, u32, u32, u32),
    pub size: (u32, u32),
}

pub trait MediaBackend: Send + Sync {
    fn open(&self, path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>>;
}

/// Which decoder opens movies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DecoderChoice {
    /// Ketkino, and FFmpeg for what Ketkino can't decode yet. The default.
    #[default]
    Auto,
    /// Ketkino only: a file it can't decode is an error.
    Ketkino,
    /// FFmpeg only.
    Ffmpeg,
}

static CHOICE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Sets the decoder (the Preferences setting). `KDCP_DECODER=auto|ketkino|ffmpeg` overrides it.
pub fn set_decoder_choice(c: DecoderChoice) {
    CHOICE.store(c as u8, std::sync::atomic::Ordering::Relaxed);
}

pub fn decoder_choice() -> DecoderChoice {
    match std::env::var("KDCP_DECODER").as_deref() {
        Ok("ketkino") => DecoderChoice::Ketkino,
        Ok("ffmpeg") => DecoderChoice::Ffmpeg,
        Ok("auto") => DecoderChoice::Auto,
        _ => match CHOICE.load(std::sync::atomic::Ordering::Relaxed) {
            1 => DecoderChoice::Ketkino,
            2 => DecoderChoice::Ffmpeg,
            _ => DecoderChoice::Auto,
        },
    }
}

/// Opens a movie (or audio file) with the chosen decoder, falling back to FFmpeg under
/// [`DecoderChoice::Auto`] when Ketkino can't open or decode the file.
pub fn open_movie(path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
    match decoder_choice() {
        DecoderChoice::Ffmpeg => FfmpegBackend.open(path, streams),
        DecoderChoice::Ketkino => KetkinoBackend.open(path, streams),
        DecoderChoice::Auto => KetkinoBackend.open(path, streams).or_else(|e| {
            tracing::info!("Ketkino can't read {} ({e}); using FFmpeg", path.display());
            FfmpegBackend.open(path, streams)
        }),
    }
}

/// Like [`open_movie`] for previews, where FFmpeg takes its quick colour conversion.
pub fn open_movie_preview(path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
    match decoder_choice() {
        DecoderChoice::Ffmpeg => FfmpegBackend.open_fast(path, streams),
        DecoderChoice::Ketkino => KetkinoBackend.open(path, streams),
        DecoderChoice::Auto => KetkinoBackend.open(path, streams).or_else(|e| {
            tracing::info!("Ketkino can't read {} ({e}); using FFmpeg", path.display());
            FfmpegBackend.open_fast(path, streams)
        }),
    }
}
