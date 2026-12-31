//! Subtitles (plan §7.1 "Timed text"): import SRT, ASS/SSA and SMPTE/Interop DCP subtitle XML
//! into one model; export SMPTE ST 428-7 XML (wrapped into a timed-text MXF by `kdcp-mxf`);
//! and render for burn-in.
//!
//! Positions follow the DCP convention: a line is anchored to the top, centre or bottom of the
//! picture (`v_align`) and offset from that edge by `v_position`, a fraction of the picture
//! height. Times are seconds from the start of the subtitle file.

mod ass;
mod dcsubtitle;
mod imsc;
pub mod render;
mod smpte;
mod splice;
mod srt;

use std::path::Path;

pub use imsc::{IMSC1_TEXT_NS, Imsc1Options, write_imsc1};
pub use render::{Burner, DEFAULT_FONT};
pub use smpte::{InteropOptions, SMPTE_SUBTITLE_NS, SmpteOptions, write_interop, write_smpte};

pub use splice::{
    MIN_FRAMES, SpliceOptions, SplicePiece, Spliced, dcp_xml_resources, splice_dcp_xml,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(std::path::PathBuf, std::io::Error),
    #[error("{format} line {line}: {message}")]
    Parse {
        format: &'static str,
        line: usize,
        message: String,
    },
    #[error("XML: {0}")]
    Xml(String),
    #[error("{0}: unknown subtitle format (expected .srt, .ass, .ssa or .xml)")]
    UnknownFormat(std::path::PathBuf),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A subtitle file's contents.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subtitles {
    /// RFC 5646 language if the file says (DCP XML does; SRT doesn't).
    pub language: Option<String>,
    pub entries: Vec<Subtitle>,
}

/// One subtitle: lines shown together from `start` to `end` (seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct Subtitle {
    pub start: f64,
    pub end: f64,
    pub lines: Vec<Line>,
    /// Seconds to fade in at `start` and out before `end` (0 = cut).
    pub fade_in: f64,
    pub fade_out: f64,
}

impl Subtitle {
    /// Opacity (0–1) at `t` seconds: ramps up over `fade_in` and down over `fade_out`.
    pub fn opacity_at(&self, t: f64) -> f64 {
        let mut a: f64 = 1.0;
        if self.fade_in > 0.0 {
            a = a.min((t - self.start) / self.fade_in);
        }
        if self.fade_out > 0.0 {
            a = a.min((self.end - t) / self.fade_out);
        }
        a.clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VAlign {
    Top,
    Center,
    #[default]
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HAlign {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub spans: Vec<Span>,
    pub v_align: VAlign,
    /// Offset from the `v_align` edge, as a fraction of the picture height (0.08 = 8%).
    pub v_position: f64,
    pub h_align: HAlign,
    /// Offset from the `h_align` edge, as a fraction of the picture width.
    pub h_position: f64,
}

impl Line {
    /// The line's text without styling.
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

/// A run of text with one style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub italic: bool,
    pub bold: bool,
    pub underline: bool,
    /// RGB, or `None` for the default colour.
    pub colour: Option<[u8; 3]>,
}

/// Bottom of the lowest line for files without positions (SRT, ASS defaults): 8% up.
pub const DEFAULT_BOTTOM: f64 = 0.08;
/// Distance between stacked lines, as a fraction of picture height (about 1.2× a 42-point
/// line at the DCP convention of 792 points per picture height).
pub const LINE_STEP: f64 = 0.065;

/// Stacks text lines from the bottom: the last line at [`DEFAULT_BOTTOM`], earlier ones above.
pub(crate) fn stack_bottom(lines: Vec<Vec<Span>>, h_align: HAlign) -> Vec<Line> {
    let n = lines.len();
    lines
        .into_iter()
        .enumerate()
        .map(|(i, spans)| Line {
            spans,
            v_align: VAlign::Bottom,
            v_position: DEFAULT_BOTTOM + (n - 1 - i) as f64 * LINE_STEP,
            h_align,
            h_position: 0.0,
        })
        .collect()
}

impl Subtitles {
    /// Loads a subtitle file, choosing the parser by extension.
    pub fn load(path: &Path) -> Result<Subtitles> {
        let bytes = std::fs::read(path).map_err(|e| Error::Io(path.into(), e))?;
        let text = decode_text(&bytes);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("srt") => srt::parse(&text),
            Some("ass" | "ssa") => ass::parse(&text),
            Some("xml") => dcsubtitle::parse(&text),
            _ => Err(Error::UnknownFormat(path.into())),
        }
    }

    /// Parses SubRip text (for tests and tools that already hold the text).
    pub fn load_str_srt(text: &str) -> Subtitles {
        srt::parse(text).expect("SRT parses")
    }

    /// Parses SMPTE or Interop DCP subtitle XML (times are seconds from the start of the file).
    pub fn parse_dcp_xml(xml: &str) -> Result<Subtitles> {
        dcsubtitle::parse(xml)
    }

    /// Entries sorted by start time, with empty ones dropped.
    pub fn normalised(mut self) -> Subtitles {
        self.entries
            .retain(|e| e.end > e.start && e.lines.iter().any(|l| !l.text().trim().is_empty()));
        self.entries.sort_by(|a, b| a.start.total_cmp(&b.start));
        self
    }

    /// Sets the fade-in and fade-out (seconds) of every subtitle, each limited to half the
    /// subtitle's length so the two never overlap.
    pub fn with_fades(mut self, fade_in: f64, fade_out: f64) -> Subtitles {
        for e in &mut self.entries {
            let half = (e.end - e.start) / 2.0;
            e.fade_in = fade_in.clamp(0.0, half);
            e.fade_out = fade_out.clamp(0.0, half);
        }
        self
    }

    /// Shifts every time by `offset` seconds (for placing the file on the timeline) and keeps
    /// the parts inside `0..length`.
    pub fn shifted(&self, offset: f64, length: f64) -> Subtitles {
        let entries = self
            .entries
            .iter()
            .filter_map(|e| {
                let (start, end) = ((e.start + offset).max(0.0), (e.end + offset).min(length));
                (end > start).then(|| Subtitle {
                    start,
                    end,
                    lines: e.lines.clone(),
                    fade_in: e.fade_in,
                    fade_out: e.fade_out,
                })
            })
            .collect();
        Subtitles {
            language: self.language.clone(),
            entries,
        }
    }
}

/// When the blank subtitle of an empty reel starts and ends, in seconds. Checkers treat it like
/// any other: Bv2.1 wants nothing in a DCP's first 4 s, and a gap before the next reel's first.
pub(crate) fn blank_span(reel_duration: f64) -> (f64, f64) {
    if reel_duration >= 5.0 {
        (4.0, 4.8)
    } else {
        (0.0, reel_duration)
    }
}

/// UTF-8 (with or without BOM), else UTF-16 with BOM, else Latin-1 (old SRTs).
fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if bytes.len() >= 2 && (bytes[..2] == [0xFF, 0xFE] || bytes[..2] == [0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| {
                if le {
                    u16::from_le_bytes(c)
                } else {
                    u16::from_be_bytes(c)
                }
            })
            .collect();
        return String::from_utf16_lossy(&units);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

/// Parses simple inline HTML-ish styling used by SRT: `<i>`, `<b>`, `<u>`,
/// `<font color="#rrggbb">` (other tags are dropped).
pub(crate) fn parse_tags(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut style = Span::default();
    let mut colours: Vec<Option<[u8; 3]>> = Vec::new();
    let mut cur = String::new();
    let mut rest = text;
    let flush = |cur: &mut String, style: &Span, spans: &mut Vec<Span>| {
        if !cur.is_empty() {
            spans.push(Span {
                text: std::mem::take(cur),
                ..style.clone()
            });
        }
    };
    while let Some(lt) = rest.find('<') {
        cur.push_str(&rest[..lt]);
        let Some(gt) = rest[lt..].find('>') else {
            cur.push_str(&rest[lt..]);
            rest = "";
            break;
        };
        let tag = rest[lt + 1..lt + gt].trim().to_ascii_lowercase();
        rest = &rest[lt + gt + 1..];
        flush(&mut cur, &style, &mut spans);
        match tag.as_str() {
            "i" => style.italic = true,
            "/i" => style.italic = false,
            "b" => style.bold = true,
            "/b" => style.bold = false,
            "u" => style.underline = true,
            "/u" => style.underline = false,
            "/font" => style.colour = colours.pop().flatten(),
            t if t.starts_with("font") => {
                colours.push(style.colour);
                if let Some(c) = t.split("color=").nth(1).and_then(|v| {
                    parse_colour(v.trim_matches(|c| c == '"' || c == '\'' || c == ' '))
                }) {
                    style.colour = Some(c);
                }
            }
            _ => {}
        }
    }
    cur.push_str(rest);
    flush(&mut cur, &style, &mut spans);
    spans
}

/// `#rrggbb`, `rrggbb` or a few colour names.
pub(crate) fn parse_colour(v: &str) -> Option<[u8; 3]> {
    let v = v.trim().trim_start_matches('#');
    let named = match v {
        "white" => Some([255, 255, 255]),
        "black" => Some([0, 0, 0]),
        "red" => Some([255, 0, 0]),
        "green" => Some([0, 128, 0]),
        "blue" => Some([0, 0, 255]),
        "yellow" => Some([255, 255, 0]),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if v.len() >= 6 && v.is_char_boundary(6) {
        let h = |i: usize| u8::from_str_radix(&v[i..i + 2], 16).ok();
        return Some([h(0)?, h(2)?, h(4)?]);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_tags_become_spans() {
        let s = parse_tags("plain <i>italic <b>both</b></i> <font color=\"#ff8000\">orange</font>");
        let texts: Vec<_> = s
            .iter()
            .map(|s| (s.text.as_str(), s.italic, s.bold, s.colour))
            .collect();
        assert_eq!(
            texts,
            vec![
                ("plain ", false, false, None),
                ("italic ", true, false, None),
                ("both", true, true, None),
                (" ", false, false, None),
                ("orange", false, false, Some([255, 128, 0])),
            ]
        );
    }

    #[test]
    fn encodings_and_shifting() {
        assert_eq!(decode_text(&[0xEF, 0xBB, 0xBF, b'a']), "a");
        assert_eq!(decode_text(&[0xFF, 0xFE, b'h', 0, b'i', 0]), "hi");
        assert_eq!(decode_text(&[b'c', 0xE9]), "cé");
        let subs = Subtitles {
            language: None,
            entries: vec![Subtitle {
                start: 1.0,
                end: 3.0,
                lines: stack_bottom(vec![parse_tags("x")], HAlign::Center),
                fade_in: 0.0,
                fade_out: 0.0,
            }],
        };
        let s = subs.shifted(-2.0, 10.0);
        assert_eq!((s.entries[0].start, s.entries[0].end), (0.0, 1.0));
        let tail = subs.shifted(8.0, 10.0); // 9..11 cut to 9..10
        assert_eq!((tail.entries[0].start, tail.entries[0].end), (9.0, 10.0));
        assert!(subs.shifted(20.0, 10.0).entries.is_empty());
    }
}
