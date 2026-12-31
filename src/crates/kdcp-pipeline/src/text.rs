//! Subtitles in a make: load each subtitle content onto the DCP timeline, then either burn it
//! into the picture (the video workers ask [`BurnIn::lines_at`]) or write one SMPTE
//! timed-text track per reel (XML + MXF with the subtitle font embedded), or for Interop one
//! `DCSubtitle` XML per reel next to a shared font file.

use std::ops::Range;
use std::path::Path;

use anyhow::Context;
use kdcp_core::{FrameRate, Timestamp, Uuid};
use kdcp_mxf::{ContentKey, Essence, TimedTextInfo, TrackFileWriter, WriterOptions};
use kdcp_project::playlist::Playlist;
use kdcp_project::{Content, Film};
use kdcp_subs::{
    InteropOptions, Line, SMPTE_SUBTITLE_NS, SmpteOptions, Subtitle, Subtitles, VAlign,
    write_interop, write_smpte,
};

/// Subtitles of one content item on the DCP timeline (times in DCP seconds).
pub(crate) struct PlacedText {
    pub subs: Subtitles,
    pub burn_in: bool,
    pub language: String,
    pub size: u32,
}

/// Loads every subtitle content in use, placed and offset as its settings say.
pub(crate) fn load(film: &Film, playlist: &Playlist) -> anyhow::Result<Vec<PlacedText>> {
    let fps = playlist.edit_rate.to_f64();
    let mut out = Vec::new();
    for p in playlist.pieces.iter().filter(|p| p.has_text) {
        let c = &film.content[p.content];
        let subs = Subtitles::load(&c.path)
            .with_context(|| format!("{}", c.path.display()))?
            .normalised()
            .with_fades(c.text.fade_in, c.text.fade_out);
        // File time 0 is at DCP frame `start - trim_start`; keep only the piece's span.
        let offset = (p.start as f64 - p.trim_start as f64) / fps;
        let mut placed = subs.shifted(offset, p.end() as f64 / fps);
        placed.entries.retain(|e| e.end > p.start as f64 / fps);
        for e in &mut placed.entries {
            e.start = e.start.max(p.start as f64 / fps);
            for l in &mut e.lines {
                offset_line(l, c);
            }
        }
        out.push(PlacedText {
            language: c
                .text
                .language
                .clone()
                .or_else(|| subs.language.clone())
                .unwrap_or_else(|| film.audio.language.clone()),
            subs: placed,
            burn_in: c.text.burn_in,
            size: c.text.size,
        });
    }
    Ok(out)
}

/// Applies the Timed Text tab's X/Y offsets (positive moves right/up).
fn offset_line(l: &mut Line, c: &Content) {
    l.v_position += match l.v_align {
        VAlign::Bottom | VAlign::Center => c.text.y_offset,
        VAlign::Top => -c.text.y_offset,
    };
    l.h_position += match l.h_align {
        kdcp_subs::HAlign::Right => -c.text.x_offset,
        _ => c.text.x_offset,
    };
}

/// Burn-in subtitles indexed by DCP frame.
pub(crate) struct BurnIn {
    /// (first frame, end frame, subtitle, font size).
    entries: Vec<(u64, u64, Subtitle, u32)>,
    fps: f64,
    /// Hash of everything above, part of every frame's cache key.
    pub fingerprint: [u8; 32],
}

impl BurnIn {
    pub fn new(texts: &[PlacedText], playlist: &Playlist) -> Option<BurnIn> {
        let fps = playlist.edit_rate.to_f64();
        let mut entries: Vec<(u64, u64, Subtitle, u32)> = texts
            .iter()
            .filter(|t| t.burn_in)
            .flat_map(|t| {
                t.subs.entries.iter().map(move |e| {
                    let first = (e.start * fps).round() as u64;
                    let end = (e.end * fps).round() as u64;
                    (first, end, e.clone(), t.size)
                })
            })
            .filter(|e| e.1 > e.0)
            .collect();
        if entries.is_empty() {
            return None;
        }
        entries.sort_by_key(|e| e.0);
        let mut h = blake3::Hasher::new();
        h.update(format!("{entries:?}").as_bytes());
        Some(BurnIn {
            fingerprint: *h.finalize().as_bytes(),
            entries,
            fps,
        })
    }

    /// Indices of the subtitles showing at `frame` (for cache keys) and their lines with sizes.
    pub fn at(&self, frame: u64) -> Vec<(usize, f32)> {
        self.entries
            .iter()
            .enumerate()
            .take_while(|(_, e)| e.0 <= frame)
            .filter(|(_, e)| frame < e.1)
            .map(|(i, _)| (i, self.opacity(i, frame)))
            .collect()
    }

    pub fn lines(&self, index: usize) -> (&[Line], u32) {
        let e = &self.entries[index];
        (&e.2.lines, e.3)
    }

    /// Opacity of subtitle `index` on `frame` (below 1 while it fades in or out).
    pub fn opacity(&self, index: usize, frame: u64) -> f32 {
        let e = &self.entries[index].2;
        e.opacity_at((frame as f64 + 0.5) / self.fps) as f32
    }
}

/// A written subtitle track file.
pub(crate) struct TextReel {
    pub id: Uuid,
    pub file_name: String,
    pub language: String,
    /// Further files the track needs (Interop: the font, on the first reel only), as
    /// (asset id, file name).
    pub extra: Vec<(Uuid, String)>,
}

/// An Interop language name for an RFC 5646 code (`DCSubtitle` has no codes).
fn interop_language(code: &str) -> String {
    let name = match code.split('-').next().unwrap_or(code) {
        "en" => "English",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "nl" => "Dutch",
        "sv" => "Swedish",
        "da" => "Danish",
        "nb" | "no" => "Norwegian",
        "fi" => "Finnish",
        "pl" => "Polish",
        "ru" => "Russian",
        "ja" => "Japanese",
        "ko" => "Korean",
        "zh" => "Chinese",
        "ar" => "Arabic",
        "tr" => "Turkish",
        _ => return code.to_string(),
    };
    name.to_string()
}

/// Writes one timed-text MXF per reel for the non-burned subtitles. `None` when there are no
/// such subtitles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_tracks(
    film: &Film,
    texts: &[PlacedText],
    reels: &[Range<u64>],
    fps: FrameRate,
    dir: &Path,
    key: Option<ContentKey>,
    name: &str,
    issue_date: Timestamp,
) -> anyhow::Result<Option<Vec<TextReel>>> {
    let tracks: Vec<&PlacedText> = texts.iter().filter(|t| !t.burn_in).collect();
    let Some(first) = tracks.first() else {
        return Ok(None);
    };
    let mut all: Vec<Subtitle> = tracks
        .iter()
        .flat_map(|t| t.subs.entries.iter().cloned())
        .collect();
    all.sort_by(|a, b| a.start.total_cmp(&b.start));
    let subs = Subtitles {
        language: Some(first.language.clone()),
        entries: all,
    };
    write_subtitles(&TrackSpec {
        subs: &subs,
        language: &first.language,
        size: first.size,
        reels,
        fps,
        dir,
        key,
        interop: film.dcp.standard == kdcp_dcp::Standard::Interop,
        name,
        annotation: &film.name,
        issue_date,
    })
    .map(Some)
}

/// A subtitle track to write: `subs` on the DCP timeline, one file per reel.
pub(crate) struct TrackSpec<'a> {
    pub subs: &'a Subtitles,
    pub language: &'a str,
    pub size: u32,
    pub reels: &'a [Range<u64>],
    pub fps: FrameRate,
    pub dir: &'a Path,
    pub key: Option<ContentKey>,
    pub interop: bool,
    pub name: &'a str,
    pub annotation: &'a str,
    pub issue_date: Timestamp,
}

/// The subtitles of reel `n`, timed from its start. One that crosses a reel edge is in both reels,
/// without a fade at the join; a part under Bv2.1's minimum is left out when another reel has
/// enough of it.
fn in_reel(all: &Subtitles, reels: &[Range<u64>], n: usize, fps: f64) -> Subtitles {
    let half = 0.5 / fps;
    let min = kdcp_subs::MIN_FRAMES as f64 / fps - half;
    let bounds = |r: &Range<u64>| (r.start as f64 / fps, r.end as f64 / fps);
    let part = |s: &Subtitle, r| {
        let (a, b) = bounds(r);
        s.end.min(b) - s.start.max(a)
    };
    let (start, end) = bounds(&reels[n]);
    let entries = all
        .entries
        .iter()
        .filter(|s| {
            let own = part(s, &reels[n]);
            own >= min || !reels.iter().any(|r| part(s, r) >= min)
        })
        .cloned()
        .map(|mut s| {
            if s.start < start - half {
                s.fade_in = 0.0;
            }
            if s.end > end + half {
                s.fade_out = 0.0;
            }
            s
        })
        .collect();
    Subtitles {
        language: all.language.clone(),
        entries,
    }
    .shifted(-start, end - start)
}

/// Writes one subtitle file per reel (empty reels get an empty subtitle list: Bv2.1 wants a
/// subtitle asset in every reel once any reel has one).
pub(crate) fn write_subtitles(spec: &TrackSpec) -> anyhow::Result<Vec<TextReel>> {
    let TrackSpec {
        subs: all,
        language,
        size,
        reels,
        fps,
        dir,
        key,
        interop,
        name,
        annotation,
        issue_date,
    } = spec;
    let (fps, size) = (*fps, *size);
    let language = language.to_string();
    let f = fps.fps() as f64;
    let font_uuid = Uuid::new_v4();
    let mut out = Vec::new();
    for (i, reel) in reels.iter().enumerate() {
        let len = (reel.end - reel.start) as f64 / f;
        let in_reel = in_reel(all, reels, i, f);
        if *interop {
            // ClairMeta/DCP-o-matic layout: a folder named by the subtitle id holding the XML
            // and its font.
            let id = Uuid::new_v4();
            let font_uuid = Uuid::new_v4();
            let sub_dir = dir.join(id.to_string());
            std::fs::create_dir_all(&sub_dir).with_context(|| format!("{}", sub_dir.display()))?;
            let xml = write_interop(
                &in_reel,
                &InteropOptions {
                    id,
                    movie_title: name,
                    reel_number: i as u32 + 1,
                    language: &interop_language(&language),
                    frame_rate: fps,
                    font_id: "theFont",
                    font_uri: "font.ttf",
                    size,
                    reel_duration: len,
                },
            );
            std::fs::write(sub_dir.join("subtitle.xml"), xml)?;
            std::fs::write(sub_dir.join("font.ttf"), kdcp_subs::DEFAULT_FONT)?;
            out.push(TextReel {
                id,
                file_name: format!("{id}/subtitle.xml"),
                language: language.clone(),
                extra: vec![(font_uuid, format!("{id}/font.ttf"))],
            });
            continue;
        }
        let doc_id = Uuid::new_v4();
        let xml = write_smpte(
            &in_reel,
            &SmpteOptions {
                id: doc_id,
                content_title: name,
                annotation: Some(annotation),
                issue_date: *issue_date,
                reel_number: i as u32 + 1,
                language: &language,
                frame_rate: fps,
                font_id: "font",
                font_uuid,
                size,
                reel_duration: len,
            },
        );
        let id = Uuid::new_v4();
        let file_name = format!("sub_{id}.mxf");
        let mut w = TrackFileWriter::create(
            &dir.join(&file_name),
            Essence::TimedText(TimedTextInfo {
                edit_rate: fps,
                duration: reel.end - reel.start,
                resource_id: doc_id,
                namespace: SMPTE_SUBTITLE_NS.into(),
                language: language.clone(),
            }),
            WriterOptions {
                asset_id: id,
                key: key.clone(),
                ..WriterOptions::default()
            },
        )?;
        w.write_frame(xml.as_bytes())?;
        w.write_resource(
            font_uuid,
            "application/x-font-opentype",
            kdcp_subs::DEFAULT_FONT,
        )?;
        w.finish()?;
        out.push(TextReel {
            id,
            file_name,
            language: language.clone(),
            extra: Vec::new(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitles_across_a_reel_edge() {
        let cue = |from: f64, to: f64| Subtitle {
            start: from / 24.0,
            end: to / 24.0,
            lines: Vec::new(),
            fade_in: 0.1,
            fade_out: 0.1,
        };
        let subs = |c| Subtitles {
            language: None,
            entries: vec![c],
        };
        let reels = [0..120, 120..240];
        let frames = |c, n| -> Vec<(u64, u64, bool, bool)> {
            in_reel(&subs(c), &reels, n, 24.0)
                .entries
                .iter()
                .map(|s| {
                    let at = |t: f64| (t * 24.0).round() as u64;
                    (at(s.start), at(s.end), s.fade_in > 0.0, s.fade_out > 0.0)
                })
                .collect()
        };
        // Long enough on both sides: in both, with no fade at the join.
        assert_eq!(frames(cue(100.0, 140.0), 0), [(100, 120, true, false)]);
        assert_eq!(frames(cue(100.0, 140.0), 1), [(0, 20, false, true)]);
        // 7 frames before the edge: only the second reel has it.
        assert_eq!(frames(cue(113.0, 150.0), 0), []);
        assert_eq!(frames(cue(113.0, 150.0), 1), [(0, 30, false, true)]);
        // Short on both sides, or short to begin with: never lost.
        assert_eq!(frames(cue(110.0, 130.0), 0).len(), 1);
        assert_eq!(frames(cue(110.0, 130.0), 1).len(), 1);
        assert_eq!(frames(cue(10.0, 18.0), 0), [(10, 18, true, true)]);
        assert_eq!(frames(cue(10.0, 18.0), 1), []);
    }
}
