//! Media decoding behind the [`MediaSource`] trait (plan §5.3).
//!
//! [`KetkinoBackend`] handles video files and audio; [`ImageSequenceBackend`] handles folders of
//! numbered stills. Everything downstream sees full-range 16-bit R'G'B' frames and f32 audio.

mod ketkino;
mod sequence;
pub mod sign_language;

use std::path::{Path, PathBuf};

use kdcp_core::Rational;
use kdcp_image::Rgb16Image;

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
    /// Codec and profile as a person reads them ("AAC LC", "HE-AAC v2", "E-AC-3", "PCM 24-bit").
    pub label: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub layout: String,
    /// Speaker positions as a WAVE_FORMAT_EXTENSIBLE mask, when the file gives them.
    pub channel_mask: Option<u32>,
    /// A BWF file's time reference (its start as a time of day), in seconds.
    pub time_reference_seconds: Option<f64>,
    /// AC-3/E-AC-3 stream metadata, when the stream is one.
    pub ac3: Option<Ac3Details>,
}

/// What an AC-3/E-AC-3 stream says about itself. Nothing here is applied to the sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ac3Details {
    /// Dialogue level in dBFS (−1 … −31).
    pub dialnorm_db: i8,
    /// Two-channel Lt/Rt (matrix-encoded surround).
    pub matrix_surround: bool,
    /// Two independent mono programs (1+1), not stereo.
    pub dual_mono: bool,
    /// E-AC-3 with object audio (JOC): only the channel bed is decoded.
    pub objects: bool,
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

    /// Audio samples (per channel, at the source rate) put out as silence so far because they
    /// couldn't be decoded (damaged data). Sound passes warn when this is large.
    fn concealed_audio_samples(&self) -> u64 {
        0
    }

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

/// Opens a movie (or audio file) with Ketkino.
pub fn open_movie(path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
    KetkinoBackend.open(path, streams)
}

/// Like [`open_movie`], for previews.
pub fn open_movie_preview(path: &Path, streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
    KetkinoBackend.open(path, streams)
}
