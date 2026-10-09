//! Folders of numbered still images (PNG, TIFF, JPEG) as a video source.
//!
//! Stills carry no frame rate, so the caller supplies one (DCP-o-matic asks in the Timing tab).
//! DPX and EXR sequences go through FFmpeg's image2 demuxer instead.

use std::path::{Path, PathBuf};

use kdcp_core::Rational;
use kdcp_image::Rgb16Image;

use crate::{
    AudioBlock, Error, MediaBackend, MediaInfo, MediaSource, Result, StreamSelection, VideoFrame,
    VideoInfo,
};

/// File extensions read as images (sequences and stills).
pub const IMAGE_EXTENSIONS: [&str; 5] = ["png", "tif", "tiff", "jpg", "jpeg"];

#[derive(Clone, Copy, Debug)]
pub struct ImageSequenceBackend {
    pub frame_rate: Rational,
}

impl Default for ImageSequenceBackend {
    fn default() -> Self {
        ImageSequenceBackend {
            frame_rate: Rational::integer(24),
        }
    }
}

impl MediaBackend for ImageSequenceBackend {
    fn open(&self, path: &Path, _streams: StreamSelection) -> Result<Box<dyn MediaSource>> {
        Ok(Box::new(ImageSequence::open(path, self.frame_rate)?))
    }
}

pub struct ImageSequence {
    info: MediaInfo,
    files: Vec<PathBuf>,
    next: usize,
}

impl ImageSequence {
    pub fn open(dir: &Path, frame_rate: Rational) -> Result<Self> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
            })
            .collect();
        // Natural order so frame_9 sorts before frame_10 even without zero padding.
        files.sort_by_key(|p| natural_key(p));
        let first = files.first().ok_or_else(|| {
            Error::Sequence(format!("no PNG, TIFF or JPEG files in {}", dir.display()))
        })?;
        let probe = load_image(first)?;
        let duration = files.len() as f64 / frame_rate.to_f64();
        let info = MediaInfo {
            path: dir.to_path_buf(),
            format: "image sequence".into(),
            duration_seconds: Some(duration),
            video: Some(VideoInfo {
                codec: first
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase(),
                width: probe.width(),
                height: probe.height(),
                frame_rate,
                sample_aspect: Rational::integer(1),
                frames: Some(files.len() as u64),
                colour_space: "rgb".into(),
                full_range: true,
            }),
            audio: Vec::new(),
        };
        Ok(ImageSequence {
            info,
            files,
            next: 0,
        })
    }
}

impl MediaSource for ImageSequence {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, seconds: f64) -> Result<()> {
        let rate = self
            .info
            .video
            .as_ref()
            .map_or(24.0, |v| v.frame_rate.to_f64());
        self.next = ((seconds * rate).round().max(0.0) as usize).min(self.files.len());
        Ok(())
    }

    fn next_video(&mut self) -> Result<Option<VideoFrame>> {
        let Some(path) = self.files.get(self.next) else {
            return Ok(None);
        };
        let rate = self
            .info
            .video
            .as_ref()
            .map_or(24.0, |v| v.frame_rate.to_f64());
        let frame = VideoFrame {
            image: load_image(path)?,
            time_seconds: self.next as f64 / rate,
        };
        self.next += 1;
        Ok(Some(frame))
    }

    fn next_audio(&mut self) -> Result<Option<AudioBlock>> {
        Ok(None)
    }
}

/// Loads one PNG, TIFF or JPEG as 16-bit RGB (also used for still-image content).
pub fn load_image(path: &Path) -> Result<Rgb16Image> {
    let img = image::open(path)
        .map_err(|e| Error::Sequence(format!("{}: {e}", path.display())))?
        .into_rgb16();
    let (w, h) = img.dimensions();
    Rgb16Image::from_vec(w, h, img.into_raw()).map_err(|e| Error::Sequence(e.to_string()))
}

/// Splits a file name into text and number runs so numbers compare numerically.
fn natural_key(path: &Path) -> Vec<(String, u64)> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let mut key = Vec::new();
    let mut text = String::new();
    let mut digits = String::new();
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            if !digits.is_empty() {
                key.push((
                    std::mem::take(&mut text),
                    digits.parse().unwrap_or(u64::MAX),
                ));
                digits.clear();
            }
            text.push(ch);
        }
    }
    key.push((text, digits.parse().unwrap_or(0)));
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut names: Vec<PathBuf> = ["f10.png", "f9.png", "f100.png", "f1.png"]
            .iter()
            .map(PathBuf::from)
            .collect();
        names.sort_by_key(|p| natural_key(p));
        let sorted: Vec<_> = names.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(sorted, ["f1.png", "f9.png", "f10.png", "f100.png"]);
    }

    #[test]
    fn reads_a_png_sequence() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..3u16 {
            let img = image::ImageBuffer::<image::Rgb<u16>, _>::from_pixel(
                4,
                2,
                image::Rgb([i * 1000, 0, 65535]),
            );
            img.save(dir.path().join(format!("frame_{i}.png"))).unwrap();
        }
        let mut seq = ImageSequence::open(dir.path(), Rational::integer(25)).unwrap();
        assert_eq!(seq.info().video.as_ref().unwrap().frames, Some(3));
        let f = seq.next_video().unwrap().unwrap();
        assert_eq!(f.image.pixel(0, 0), [0, 0, 65535]);
        seq.seek(2.0 / 25.0).unwrap();
        let last = seq.next_video().unwrap().unwrap();
        assert_eq!(last.image.pixel(3, 1), [2000, 0, 65535]);
        assert!((last.time_seconds - 0.08).abs() < 1e-9);
        assert!(seq.next_video().unwrap().is_none());
    }
}
