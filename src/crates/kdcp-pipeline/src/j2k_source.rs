//! JPEG2000 picture as content: a folder of `.j2c` codestreams or a DCP picture track file
//! (`.mxf`). Frames are X'Y'Z' already, so a conformant one is copied into the new MXF as it
//! is ([`J2kSource::codestream`]); the others are decoded ([`J2kMedia`]) and go through the
//! ordinary pipeline, which encodes them again.

use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use kdcp_core::Rational;
use kdcp_image::colour::{ColourConversion, Primaries, dcdm_decode, xyz_to_display};
use kdcp_image::{Rgb16Image, Xyz12Image};
use kdcp_j2k::{J2kDecoder, OpenJpeg};
use kdcp_media::{
    AudioBlock, Error as MediaError, MediaInfo, MediaSource, Result as MediaResult, VideoFrame,
    VideoInfo,
};
use kdcp_mxf::TrackFile;
use rayon::prelude::*;

/// Extensions of raw JPEG2000 codestreams.
pub const J2K_EXTENSIONS: [&str; 2] = ["j2c", "j2k"];

/// The colour conversion that undoes [`xyz_to_rgb16`]: what J2K content must be encoded with
/// when it has to be re-encoded.
pub const J2K_COLOUR: ColourConversion = ColourConversion::DCI_P3;

/// Where the codestreams are.
enum Frames {
    Files(Vec<PathBuf>),
    Mxf(Box<TrackFile>),
}

pub struct J2kSource {
    frames: Frames,
    /// Frame size (from the first codestream or the descriptor) and the frame rate the source
    /// states, if any.
    pub width: u32,
    pub height: u32,
    pub rate: Option<Rational>,
    count: u64,
}

impl J2kSource {
    /// Opens a folder with `.j2c`/`.j2k` files or a picture MXF; `None` when `path` is
    /// neither (so the caller falls back to the other readers).
    pub fn open(path: &Path) -> anyhow::Result<Option<J2kSource>> {
        if path.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(path)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| J2K_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
                })
                .collect();
            if files.is_empty() {
                return Ok(None);
            }
            files.sort_by_key(|p| natural_key(p));
            let first = std::fs::read(&files[0]).with_context(|| files[0].display().to_string())?;
            let info = kdcp_j2k::inspect::parse(&first)
                .with_context(|| format!("{}", files[0].display()))?;
            return Ok(Some(J2kSource {
                count: files.len() as u64,
                frames: Frames::Files(files),
                width: info.width,
                height: info.height,
                rate: None,
            }));
        }
        let is_mxf = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mxf"));
        if !is_mxf {
            return Ok(None);
        }
        let Ok(mut tf) = TrackFile::open(path) else {
            return Ok(None);
        };
        let kdcp_mxf::Descriptor::Picture { width, height, .. } = *tf.descriptor() else {
            return Ok(None);
        };
        if tf.key_id().is_some() {
            bail!(
                "{} is encrypted: decrypt it first (or use the DCP as a base with `kdcp edit` or `kdcp merge`)",
                path.display()
            );
        }
        if tf.is_stereo() {
            bail!(
                "{} is a stereoscopic track file: use its DCP as a base with `kdcp merge`",
                path.display()
            );
        }
        // Make sure frames can be read at all.
        tf.read_frame(0, None)
            .with_context(|| path.display().to_string())?;
        let (n, d) = tf.edit_rate();
        Ok(Some(J2kSource {
            count: tf.duration(),
            width,
            height,
            rate: Rational::new(n as i64, d as i64).ok(),
            frames: Frames::Mxf(Box::new(tf)),
        }))
    }

    pub fn frames(&self) -> u64 {
        self.count
    }

    /// The raw codestream of frame `n`.
    pub fn codestream(&mut self, n: u64) -> anyhow::Result<Vec<u8>> {
        match &mut self.frames {
            Frames::Files(files) => {
                let p = files
                    .get(n as usize)
                    .ok_or_else(|| anyhow!("no frame {n}"))?;
                std::fs::read(p).with_context(|| p.display().to_string())
            }
            Frames::Mxf(tf) => Ok(tf.read_frame(n, None)?),
        }
    }

    /// Where frame `n` came from, for messages.
    pub fn describe(&self, n: u64) -> String {
        match &self.frames {
            Frames::Files(files) => files
                .get(n as usize)
                .map_or_else(|| format!("frame {n}"), |p| p.display().to_string()),
            Frames::Mxf(_) => format!("frame {n} of the track file"),
        }
    }
}

/// Why codestream `cs` can't be copied into a DCP made with `params` (`None`: it can).
pub fn copy_problem(cs: &[u8], params: &kdcp_j2k::J2kParams) -> Option<String> {
    match kdcp_j2k::inspect::parse(cs) {
        Err(e) => Some(e.to_string()),
        Ok(info) => {
            let v = kdcp_j2k::inspect::dci_violations(&info, params);
            (!v.is_empty()).then(|| v.join("; "))
        }
    }
}

/// Decodes X'Y'Z' to R'G'B' 16-bit (DCI-P3 primaries, gamma 2.6): the inverse of
/// [`J2K_COLOUR`]. Values beyond the P3 gamut or above the 48 cd/m² white clip.
pub fn xyz_to_rgb16(xyz: &Xyz12Image) -> Rgb16Image {
    let (w, h) = (xyz.width(), xyz.height());
    let m = xyz_to_display(&Primaries::DCI_P3).map(|r| r.map(|c| c as f32));
    let decode: Vec<f32> = (0..4096u16).map(|c| dcdm_decode(c) as f32).collect();
    let mut out = vec![0u16; w as usize * h as usize * 3];
    out.par_chunks_mut(w as usize * 3)
        .zip(xyz.data().par_chunks(w as usize * 3))
        .for_each(|(dst, src)| {
            for (d, s) in dst
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<3>().0)
            {
                let v = [0, 1, 2].map(|i| decode[(s[i] as usize).min(4095)]);
                for (o, row) in d.iter_mut().zip(&m) {
                    let lin = (row[0] * v[0] + row[1] * v[1] + row[2] * v[2]).clamp(0.0, 1.0);
                    *o = (lin.powf(1.0 / 2.6) * 65535.0 + 0.5) as u16;
                }
            }
        });
    Rgb16Image::from_vec(w, h, out).expect("buffer sized for the image")
}

/// A [`MediaSource`] that decodes a [`J2kSource`], for the frames that can't be copied and for
/// previews.
pub struct J2kMedia {
    src: J2kSource,
    info: MediaInfo,
    next: u64,
    rate: f64,
}

impl J2kMedia {
    pub fn new(src: J2kSource, path: &Path, rate: Rational) -> J2kMedia {
        let info = MediaInfo {
            path: path.to_path_buf(),
            format: "jpeg2000".into(),
            duration_seconds: Some(src.frames() as f64 / rate.to_f64()),
            video: Some(VideoInfo {
                codec: "jpeg2000".into(),
                width: src.width,
                height: src.height,
                frame_rate: rate,
                sample_aspect: Rational::integer(1),
                frames: Some(src.frames()),
                colour_space: "xyz".into(),
                full_range: true,
            }),
            audio: Vec::new(),
        };
        J2kMedia {
            src,
            info,
            next: 0,
            rate: rate.to_f64(),
        }
    }
}

impl MediaSource for J2kMedia {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn seek(&mut self, seconds: f64) -> MediaResult<()> {
        self.next = ((seconds * self.rate).round().max(0.0) as u64).min(self.src.frames());
        Ok(())
    }

    fn next_video(&mut self) -> MediaResult<Option<VideoFrame>> {
        if self.next >= self.src.frames() {
            return Ok(None);
        }
        let n = self.next;
        let what = self.src.describe(n);
        let bad = |e: String| MediaError::Decode(format!("{what}: {e}"));
        let cs = self.src.codestream(n).map_err(|e| bad(e.to_string()))?;
        let xyz = OpenJpeg.decode(&cs, 0).map_err(|e| bad(e.to_string()))?;
        self.next += 1;
        Ok(Some(VideoFrame {
            image: xyz_to_rgb16(&xyz),
            time_seconds: n as f64 / self.rate,
        }))
    }

    fn skip_video(&mut self) -> MediaResult<bool> {
        let more = self.next < self.src.frames();
        self.next += u64::from(more);
        Ok(more)
    }

    fn next_audio(&mut self) -> MediaResult<Option<AudioBlock>> {
        Ok(None)
    }
}

/// Splits a file name into text and number runs so numbers compare numerically.
fn natural_key(path: &Path) -> Vec<(String, u64)> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let mut key = Vec::new();
    let (mut text, mut digits) = (String::new(), String::new());
    let flush = |key: &mut Vec<(String, u64)>, text: &mut String, digits: &mut String| {
        key.push((std::mem::take(text), digits.parse().unwrap_or(0)));
        digits.clear();
    };
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            if !digits.is_empty() {
                flush(&mut key, &mut text, &mut digits);
            }
            text.push(ch);
        }
    }
    flush(&mut key, &mut text, &mut digits);
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_and_non_j2k_folders() {
        let dir = tempfile::tempdir().unwrap();
        assert!(J2kSource::open(dir.path()).unwrap().is_none());
        let mut names = vec!["f_10.j2c", "f_9.j2c", "f_100.j2c"];
        names.sort_by_key(|n| natural_key(Path::new(n)));
        assert_eq!(names, ["f_9.j2c", "f_10.j2c", "f_100.j2c"]);
    }

    #[test]
    fn xyz_round_trips_through_p3() {
        // Colours inside the P3 gamut survive RGB → XYZ → RGB to within a few codes.
        let rgb =
            Rgb16Image::from_vec(2, 1, vec![30000, 30000, 30000, 12000, 40000, 20000]).unwrap();
        let xyz = kdcp_image::colour::XyzConverter::new(&J2K_COLOUR).convert_rgb16(&rgb);
        let back = xyz_to_rgb16(&xyz);
        for (a, b) in rgb.data().iter().zip(back.data()) {
            assert!((*a as i32 - *b as i32).abs() < 200, "{a} vs {b}");
        }
    }
}
