//! Still images (PNG, JPEG, TIFF, DPX) as one-frame media, and numbered sequences of them.

use crate::{ContainerKind, Demuxer, MediaInfo, SeekMode, StreamInfo, VideoInfo};
use ketkino_core::{
    ByteSource, CodecId, ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, Error, FileSource, Packet, Rational, Result, StreamKind, Timestamp,
    TransferFunction,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct ImageDemuxer {
    /// One source per frame.
    frames: Vec<Arc<dyn ByteSource>>,
    info: MediaInfo,
    next: usize,
}

/// Width and height from the file header.
fn dimensions(kind: ContainerKind, src: &dyn ByteSource) -> Result<(u32, u32)> {
    if kind == ContainerKind::Dpx {
        let mut h = [0u8; 780];
        src.read_exact_at(0, &mut h)?;
        let le = &h[..4] == b"XPDS";
        let u32_at = |o: usize| {
            let b = [h[o], h[o + 1], h[o + 2], h[o + 3]];
            if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
        };
        return Ok((u32_at(772), u32_at(776)));
    }
    // The `image` crate reads just the header.
    let len = src.len().min(1 << 26) as usize;
    let mut data = vec![0u8; len];
    src.read_exact_at(0, &mut data)?;
    let fmt = match kind {
        ContainerKind::Png => image::ImageFormat::Png,
        ContainerKind::Jpeg => image::ImageFormat::Jpeg,
        _ => image::ImageFormat::Tiff,
    };
    let reader = image::ImageReader::with_format(std::io::Cursor::new(data), fmt);
    reader.into_dimensions().map_err(|e| Error::Invalid(format!("image header: {e}")))
}

fn codec_of(kind: ContainerKind) -> CodecId {
    match kind {
        ContainerKind::Png => CodecId::Png,
        ContainerKind::Jpeg => CodecId::Mjpeg,
        ContainerKind::Tiff => CodecId::Tiff,
        _ => CodecId::Dpx,
    }
}

impl ImageDemuxer {
    pub fn from_sources(kind: ContainerKind, frames: Vec<Arc<dyn ByteSource>>, fps: Rational) -> Result<Self> {
        let first = frames.first().ok_or_else(|| Error::invalid("no image frames"))?;
        let (width, height) = dimensions(kind, first.as_ref())?;
        let tb = Rational::new(fps.den, fps.num.max(1));
        let n = frames.len() as i64;
        let info = MediaInfo {
            container: kind,
            duration: Some(Timestamp::new(n, tb)),
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Video,
                codec: codec_of(kind),
                codec_tag: None,
                time_base: tb,
                duration: Some(Timestamp::new(n, tb)),
                packets: Some(n as u64),
                extradata: Vec::new(),
                language: None,
                video: Some(VideoInfo {
                    width,
                    height,
                    sar: Rational::new(1, 1),
                    avg_frame_rate: fps,
                    // Stills are full-range RGB; sRGB is assumed for the usual formats.
                    colour: ColourInfo {
                        primaries: ColourPrimaries::Bt709,
                        transfer: if kind == ContainerKind::Dpx { TransferFunction::Unspecified } else { TransferFunction::Srgb },
                        matrix: ColourMatrix::Identity,
                        range: ColourRange::Full,
                        mastering: None,
                        max_cll: None,
                    },
                    interlaced_tff: None,
                    rotation: 0,
                }),
                audio: None,
                start_timecode: None,
            }],
            metadata: Vec::new(),
        };
        Ok(ImageDemuxer { frames, info, next: 0 })
    }
}

impl Demuxer for ImageDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(src) = self.frames.get(self.next) else { return Ok(None) };
        let mut data = vec![0u8; src.len().min(1 << 31) as usize];
        src.read_exact_at(0, &mut data)?;
        let tb = self.info.streams[0].time_base;
        let mut p = Packet::new(0, data);
        p.pts = Some(Timestamp::new(self.next as i64, tb));
        p.dts = p.pts;
        p.duration = Some(Timestamp::new(1, tb));
        p.keyframe = true;
        self.next += 1;
        Ok(Some(p))
    }

    fn seek(&mut self, _stream: usize, t: Timestamp, _mode: SeekMode) -> Result<Timestamp> {
        let tb = self.info.streams[0].time_base;
        let target = t.rescale(tb);
        // Every frame stands alone.
        self.next = (target.value.max(0) as usize).min(self.frames.len());
        Ok(target)
    }
}

const IMAGE_EXTENSIONS: [&str; 7] = ["png", "jpg", "jpeg", "tif", "tiff", "dpx", "jpe"];

/// `name_00012.png` split into (prefix, number, digits, suffix).
fn split_number(name: &str) -> Option<(String, u64, usize, String)> {
    let (stem, ext) = name.rsplit_once('.')?;
    let digits = stem.chars().rev().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let (prefix, num) = stem.split_at(stem.len() - digits);
    Some((prefix.to_string(), num.parse().ok()?, digits, format!(".{ext}")))
}

/// The numbered files that continue `path` (including it): `shot_0001.png`, `shot_0002.png`, ...
pub fn sequence_files(path: &Path) -> Vec<PathBuf> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return vec![path.to_path_buf()] };
    let Some((prefix, first, digits, suffix)) = split_number(name) else { return vec![path.to_path_buf()] };
    if !IMAGE_EXTENSIONS.contains(&suffix.trim_start_matches('.').to_ascii_lowercase().as_str()) {
        return vec![path.to_path_buf()];
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut files = Vec::new();
    let mut n = first;
    loop {
        // Zero-padded to the same width, or unpadded if the width was just the number's own.
        let padded = dir.join(format!("{prefix}{n:0digits$}{suffix}"));
        if padded.is_file() {
            files.push(padded);
        } else {
            break;
        }
        n += 1;
    }
    files
}

/// Opens an image, or a numbered sequence starting at this file, at `fps` frames per second.
pub fn open_sequence(path: &Path, fps: Rational) -> Result<ImageDemuxer> {
    let files = sequence_files(path);
    let first: Arc<dyn ByteSource> = Arc::new(FileSource::open(&files[0])?);
    let kind = crate::sniff(first.as_ref())?;
    if !matches!(kind, ContainerKind::Png | ContainerKind::Jpeg | ContainerKind::Tiff | ContainerKind::Dpx) {
        return Err(Error::unsupported(format!("{} isn't a still image", path.display())));
    }
    let frames = files.iter().map(|f| FileSource::open(f).map(|s| Arc::new(s) as Arc<dyn ByteSource>)).collect::<Result<Vec<_>>>()?;
    ImageDemuxer::from_sources(kind, frames, fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_numbered_names() {
        assert_eq!(split_number("shot_0012.png"), Some(("shot_".into(), 12, 4, ".png".into())));
        assert!(split_number("a7b.dpx").is_none(), "digits must end the stem");
        assert!(split_number("poster.png").is_none());
    }
}
