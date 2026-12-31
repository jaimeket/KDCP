//! Lays the film's content on the DCP timeline and splits it into reels.
//!
//! Frame-rate changes follow DCP-o-matic:
//! - Content at about twice the DCP rate drops every other frame (**skip**, e.g. 50 → 25).
//! - Content at about half (or a third…) of the DCP rate repeats frames (**repeat**).
//! - Whatever ratio remains is a **speed change**: 25 fps content in a 24 fps DCP plays 4%
//!   slower, 23.976 plays 0.1% faster. Audio is resampled by the same factor so it stays in
//!   sync (its pitch changes, as in DCP-o-matic).
//!
//! Content without an explicit position follows the previous item. Gaps are black and silent.
//! Where video overlaps, the later content in the list is on top; overlapping audio is mixed.

use std::ops::Range;

use kdcp_core::{FrameRate, Rational};

use crate::{ContentType, Film, ReelMode};

/// How content at `source` fps maps onto a DCP (or IMF) at `dcp` fps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameRateChange {
    pub source: f64,
    pub dcp: f64,
    /// Use every other content frame.
    pub skip: bool,
    /// Show each content frame this many times.
    pub repeat: u32,
    /// DCP time runs this much faster than content time (1.0 = no speed change). Audio is
    /// resampled from `rate × speed_up` to the DCP rate.
    pub speed_up: f64,
}

impl FrameRateChange {
    /// `dcp` is the output's exact rate, [`Film::edit_rate`].
    pub fn new(source: Rational, dcp: Rational) -> Self {
        let s = source.to_f64().max(1e-6);
        let d = dcp.to_f64();
        let skip = (s / 2.0 - d).abs() < (s - d).abs();
        let repeat = if !skip && d / s >= 1.5 {
            (d / s).round() as u32
        } else {
            1
        };
        let effective = s / if skip { 2.0 } else { 1.0 } * repeat as f64;
        FrameRateChange {
            source: s,
            dcp: d,
            skip,
            repeat,
            speed_up: d / effective,
        }
    }

    /// No change at all.
    pub fn identity(dcp: Rational) -> Self {
        let d = dcp.to_f64();
        FrameRateChange {
            source: d,
            dcp: d,
            skip: false,
            repeat: 1,
            speed_up: 1.0,
        }
    }

    pub fn changes_speed(&self) -> bool {
        (self.speed_up - 1.0).abs() > 1e-9
    }

    /// DCP frames that `content_frames` content frames fill.
    pub fn dcp_frames(&self, content_frames: u64) -> u64 {
        let kept = if self.skip {
            content_frames.div_ceil(2)
        } else {
            content_frames
        };
        kept * self.repeat as u64
    }

    /// The content frame (counted from the trimmed start) shown at DCP frame `k` of the piece.
    pub fn content_frame(&self, k: u64) -> u64 {
        (k / self.repeat as u64) * if self.skip { 2 } else { 1 }
    }

    /// A human hint for the Editor ("25 fps content will be slowed down by 4.0%").
    pub fn hint(&self) -> Option<String> {
        if self.skip {
            return Some(format!(
                "{:.3} fps content: every other frame is dropped for {} fps",
                self.source,
                Self::rate(self.dcp)
            ));
        }
        if self.repeat > 1 {
            return Some(format!(
                "{:.3} fps content: each frame is shown {} times",
                self.source, self.repeat
            ));
        }
        self.changes_speed().then(|| {
            let pct = (self.speed_up - 1.0) * 100.0;
            format!(
                "{:.3} fps content will play {} by {:.1}% at {} fps",
                self.source,
                if pct > 0.0 { "faster" } else { "slower" },
                pct.abs(),
                Self::rate(self.dcp)
            )
        })
    }

    /// `24`, `23.976`.
    fn rate(fps: f64) -> f64 {
        (fps * 1000.0).round() / 1000.0
    }
}

/// One content item placed on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    /// Index into `Film::content`.
    pub content: usize,
    /// DCP frames `start..start + length`.
    pub start: u64,
    pub length: u64,
    pub frc: FrameRateChange,
    pub has_video: bool,
    pub has_audio: bool,
    /// Subtitle content (a timed-text track or burn-in).
    pub has_text: bool,
    /// Content frames trimmed from the start (video), as set in the Timing tab.
    pub trim_start: u64,
    pub kind: ContentType,
}

impl Piece {
    pub fn end(&self) -> u64 {
        self.start + self.length
    }

    pub fn range(&self) -> Range<u64> {
        self.start..self.end()
    }
}

/// The film's content on the DCP timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Playlist {
    /// The whole-number rate (timecode counts in it).
    pub frame_rate: FrameRate,
    /// The exact rate, [`Film::edit_rate`]: what times and sound are computed with.
    pub edit_rate: Rational,
    pub pieces: Vec<Piece>,
    /// Total length in frames: the end of the last piece, or up to four frames later where
    /// only every fifth frame ends on a sound sample (29.97 and 59.94 fps).
    pub length: u64,
}

impl Playlist {
    /// Builds the timeline. Content that hasn't been examined, or that has neither usable
    /// video nor audio, is left out.
    pub fn new(film: &Film) -> Playlist {
        let fps = film.frame_rate();
        let edit_rate = film.edit_rate();
        let mut pieces = Vec::new();
        let mut next = 0u64;
        for (i, c) in film.content.iter().enumerate() {
            let Some(ex) = &c.examined else { continue };
            let (has_video, has_audio, has_text) = (c.has_video(), c.has_audio(), c.has_text());
            if !has_video && !has_audio && !has_text {
                continue;
            }
            let frc = match c.frame_rate() {
                Some(r) if has_video && ex.kind != ContentType::Still => {
                    FrameRateChange::new(r, edit_rate)
                }
                _ => FrameRateChange::identity(edit_rate),
            };
            let t = &c.timing;
            let length = match (ex.kind, &ex.video) {
                (ContentType::Still, _) => t.still_length.unwrap_or(10 * fps.fps() as u64),
                // Subtitles: up to the last one's end (DCP frames), trims in DCP frames.
                (ContentType::Subtitles, _) => {
                    let total =
                        (ex.duration_seconds.unwrap_or(0.0) * edit_rate.to_f64()).ceil() as u64;
                    total.saturating_sub(t.trim_start + t.trim_end)
                }
                (_, Some(v)) if has_video => {
                    frc.dcp_frames(v.frames.saturating_sub(t.trim_start + t.trim_end))
                }
                // Audio only: duration in DCP frames, trims in DCP frames too.
                _ => {
                    let total =
                        (ex.duration_seconds.unwrap_or(0.0) * edit_rate.to_f64()).floor() as u64;
                    total.saturating_sub(t.trim_start + t.trim_end)
                }
            };
            if length == 0 {
                continue;
            }
            // Subtitles overlay the picture: without a position they start at 0 and don't push
            // later content along.
            let start = if has_text {
                t.position.unwrap_or(0)
            } else {
                let s = t.position.unwrap_or(next);
                next = s + length;
                s
            };
            pieces.push(Piece {
                content: i,
                start,
                length,
                frc,
                has_video,
                has_audio,
                has_text,
                trim_start: t.trim_start,
                kind: ex.kind,
            });
        }
        let end = pieces.iter().map(Piece::end).max().unwrap_or(0);
        Playlist {
            frame_rate: fps,
            edit_rate,
            pieces,
            length: end.next_multiple_of(cut_step(edit_rate)),
        }
    }

    /// Black frames added at the end (see [`Playlist::length`]).
    pub fn padding(&self) -> u64 {
        self.length - self.pieces.iter().map(Piece::end).max().unwrap_or(0)
    }

    /// The video piece shown at DCP frame `frame` (the latest in the list wins) and the content
    /// frame within it (counted from the file's first frame, trims included).
    pub fn video_at(&self, frame: u64) -> Option<(&Piece, u64)> {
        self.pieces
            .iter()
            .rev()
            .find(|p| p.has_video && p.range().contains(&frame))
            .map(|p| {
                let k = frame - p.start;
                let content_frame = match p.kind {
                    ContentType::Still => 0,
                    _ => p.trim_start + p.frc.content_frame(k),
                };
                (p, content_frame)
            })
    }

    /// Reel boundaries as DCP frame ranges covering `0..length`.
    pub fn reels(&self, film: &Film) -> Vec<Range<u64>> {
        let len = self.length;
        if len == 0 {
            return Vec::new();
        }
        let fps = self.frame_rate.fps() as u64;
        let mut cuts: Vec<u64> = match film.dcp.reels {
            ReelMode::Single => Vec::new(),
            ReelMode::ByContent => self.pieces.iter().map(|p| p.start).collect(),
            ReelMode::ByLength { gigabytes } => {
                // Picture bytes per frame at the film's bandwidth.
                let per_frame = film.dcp.bandwidth_mbps as f64 * 1e6 / 8.0 / fps as f64;
                let frames = ((gigabytes * 1e9 / per_frame).floor() as u64).max(fps);
                (1..len.div_ceil(frames)).map(|i| i * frames).collect()
            }
        };
        let step = cut_step(self.edit_rate);
        cuts.iter_mut().for_each(|c| *c -= *c % step);
        cuts.retain(|&c| c > 0 && c < len);
        cuts.sort_unstable();
        cuts.dedup();
        // Reels shorter than a second fail Bv2.1: fold them into their neighbour.
        let mut bounds = vec![0];
        for c in cuts {
            if c - bounds.last().copied().unwrap_or(0) >= fps && len - c >= fps {
                bounds.push(c);
            }
        }
        bounds.push(len);
        bounds.windows(2).map(|w| w[0]..w[1]).collect()
    }
}

/// Reels and the film can only end every so many frames: where a whole number of 48 kHz sound
/// samples does. A frame has 2002 at 23.976 fps, but 1601.6 at 29.97 and 800.8 at 59.94.
fn cut_step(rate: Rational) -> u64 {
    let r = rate.to_f64();
    let samples = |frames: f64| frames * 48_000.0 / r;
    let whole = |x: f64| (x - x.round()).abs() < 1e-6;
    if whole(samples(1.0)) { 1 } else { 5 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Content, Examined, ExaminedAudio, ExaminedVideo};

    fn r(n: i64, d: i64) -> Rational {
        Rational::new(n, d).unwrap()
    }

    #[test]
    fn frame_rate_changes_match_dcp_o_matic() {
        let f24 = r(24, 1);
        let f25 = r(25, 1);
        let f30 = r(30, 1);
        let c = FrameRateChange::new(r(25, 1), f24);
        assert!(!c.skip && c.repeat == 1 && (c.speed_up - 0.96).abs() < 1e-12);
        let c = FrameRateChange::new(r(24000, 1001), f24);
        assert!((c.speed_up - 1.001).abs() < 1e-9);
        let c = FrameRateChange::new(r(50, 1), f25);
        assert!(c.skip && !c.changes_speed());
        assert_eq!((c.dcp_frames(100), c.content_frame(3)), (50, 6));
        let c = FrameRateChange::new(r(15, 1), f30);
        assert_eq!((c.repeat, c.dcp_frames(10), c.content_frame(5)), (2, 20, 2));
        assert!(FrameRateChange::new(r(24, 1), f24).hint().is_none());
        assert!(
            FrameRateChange::new(r(25, 1), f24)
                .hint()
                .unwrap()
                .contains("slower")
        );
    }

    fn movie(frames: u64, fps: i64) -> Content {
        let mut c = Content::new("m.mov");
        c.set_examined(
            Examined {
                video: Some(ExaminedVideo {
                    width: 1920,
                    height: 1080,
                    frame_rate: r(fps, 1),
                    sample_aspect: r(1, 1),
                    frames,
                    colour_space: "bt709".into(),
                    full_range: false,
                }),
                audio: vec![ExaminedAudio {
                    codec: "PCM 24-bit".into(),
                    channels: 2,
                    sample_rate: 48_000,
                    layout: "stereo".into(),
                    lufs: None,
                    peak_dbfs: None,
                    problem: None,
                    channel_mask: None,
                    time_reference_seconds: None,
                    dialnorm_db: None,
                    matrix_surround: false,
                    dual_mono: false,
                    objects_dropped: false,
                }],
                ..Examined::default()
            },
            6,
        );
        c
    }

    #[test]
    fn content_follows_on_with_trims_gaps_and_overlap() {
        let mut film = Film::new("x");
        film.dcp.frame_rate = Some(FrameRate::FPS_24);
        let mut a = movie(100, 24);
        a.timing.trim_start = 10;
        film.content.push(a);
        let mut b = movie(48, 24);
        b.timing.position = Some(120); // 30-frame gap after a (90 frames)
        film.content.push(b);
        let p = Playlist::new(&film);
        assert_eq!(p.pieces[0].range(), 0..90);
        assert_eq!(p.pieces[1].range(), 120..168);
        assert_eq!(p.length, 168);
        assert_eq!(p.video_at(0).map(|(_, f)| f), Some(10));
        assert!(p.video_at(100).is_none(), "gap is black");
        assert_eq!(p.video_at(121).map(|(p, f)| (p.content, f)), Some((1, 1)));
        // The audio mapping defaulted from the examined stream: stereo → L/R of 6.
        assert_eq!(film.content[0].audio.mapping.get(1, 1), 1.0);
    }

    #[test]
    fn best_frame_rate_comes_from_the_content() {
        let mut film = Film::new("x");
        film.content.push(movie(250, 25));
        assert_eq!(film.frame_rate().fps(), 25);
    }

    #[test]
    fn reels_by_content_and_length() {
        let mut film = Film::new("x");
        film.dcp.frame_rate = Some(FrameRate::FPS_24);
        film.content.push(movie(240, 24));
        film.content.push(movie(10, 24)); // shorter than 1 s: folded into its neighbour
        film.content.push(movie(480, 24));
        let p = Playlist::new(&film);
        assert_eq!(p.reels(&film), vec![0..730]);
        film.dcp.reels = ReelMode::ByContent;
        // The 10-frame item would make a reel under 1 s, so its cut is dropped.
        assert_eq!(p.reels(&film), vec![0..240, 240..730]);
        // 150 Mbit/s at 24 fps is 781250 bytes/frame; 0.2 GB is 256 frames per reel.
        film.dcp.bandwidth_mbps = 150;
        film.dcp.reels = ReelMode::ByLength { gigabytes: 0.2 };
        assert_eq!(p.reels(&film), vec![0..256, 256..512, 512..730]);
    }
}
