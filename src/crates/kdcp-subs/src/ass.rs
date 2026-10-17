//! Advanced SubStation Alpha / SubStation Alpha (`.ass`, `.ssa`): the `[V4+ Styles]` /
//! `[V4 Styles]` and `[Events]` sections. Supported: per-style bold/italic/underline/colour
//! and alignment, `Dialogue` lines with `\N` breaks, and override tags `{\i1}`, `{\b1}`,
//! `{\u1}`, `{\c&HBBGGRR&}`, `{\anN}` / `{\aN}`. Other effects are ignored.

use std::collections::HashMap;

use crate::{
    DEFAULT_BOTTOM, Error, HAlign, LINE_STEP, Line, Result, Span, Subtitle, Subtitles, VAlign,
};

#[derive(Clone, Debug, Default)]
struct Style {
    span: Span,
    /// Numpad alignment (1–9; 2 = bottom centre).
    alignment: u8,
}

pub(crate) fn parse(text: &str) -> Result<Subtitles> {
    let mut section = String::new();
    let mut style_format: Vec<String> = Vec::new();
    let mut event_format: Vec<String> = Vec::new();
    let mut styles: HashMap<String, Style> = HashMap::new();
    let mut entries = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.starts_with('[') {
            section = line.to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let err = |m: &str| Error::Parse {
            format: "ASS",
            line: n + 1,
            message: m.into(),
        };
        if section.contains("styles") {
            if key == "Format" {
                style_format = value
                    .split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .collect();
            } else if key == "Style" {
                let f: Vec<&str> = value.split(',').map(str::trim).collect();
                let get = |name: &str| {
                    style_format
                        .iter()
                        .position(|k| k == name)
                        .and_then(|i| f.get(i))
                        .copied()
                };
                let flag = |name: &str| get(name).is_some_and(|v| v != "0");
                let style = Style {
                    span: Span {
                        text: String::new(),
                        italic: flag("italic"),
                        bold: flag("bold"),
                        underline: flag("underline"),
                        colour: get("primarycolour").and_then(ass_colour),
                    },
                    alignment: get("alignment").and_then(|a| a.parse().ok()).unwrap_or(2),
                };
                styles.insert(get("name").unwrap_or("Default").to_string(), style);
            }
        } else if section.contains("events") {
            if key == "Format" {
                event_format = value
                    .split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .collect();
            } else if key == "Dialogue" {
                // Text is the last field and may contain commas.
                let fields: Vec<&str> = value.splitn(event_format.len().max(1), ',').collect();
                let get = |name: &str| {
                    event_format
                        .iter()
                        .position(|k| k == name)
                        .and_then(|i| fields.get(i))
                        .copied()
                };
                let start = get("start")
                    .and_then(time)
                    .ok_or_else(|| err("bad Start"))?;
                let end = get("end").and_then(time).ok_or_else(|| err("bad End"))?;
                let style = get("style")
                    .and_then(|s| styles.get(s.trim_start_matches('*')))
                    .cloned()
                    .unwrap_or(Style {
                        alignment: 2,
                        ..Style::default()
                    });
                let text = get("text").unwrap_or("");
                entries.push(Subtitle {
                    start,
                    end,
                    lines: dialogue(text, &style),
                    fade_in: 0.0,
                    fade_out: 0.0,
                });
            }
        }
    }
    Ok(Subtitles {
        language: None,
        entries,
    }
    .normalised())
}

/// One Dialogue text into positioned lines.
fn dialogue(text: &str, style: &Style) -> Vec<Line> {
    let mut alignment = style.alignment;
    let mut lines: Vec<Vec<Span>> = vec![Vec::new()];
    let mut cur = style.span.clone();
    let mut rest = text;
    let push = |lines: &mut Vec<Vec<Span>>, cur: &Span, t: &str| {
        // `\N` and `\n` break lines; `\h` is a hard space.
        let t = t.replace("\\h", "\u{a0}");
        let mut parts = t.split("\\N").flat_map(|p| p.split("\\n")).peekable();
        while let Some(p) = parts.next() {
            if !p.is_empty() {
                lines.last_mut().expect("non-empty").push(Span {
                    text: p.to_string(),
                    ..cur.clone()
                });
            }
            if parts.peek().is_some() {
                lines.push(Vec::new());
            }
        }
    };
    while let Some(open) = rest.find('{') {
        push(&mut lines, &cur, &rest[..open]);
        let close = rest[open..].find('}').map_or(rest.len(), |c| open + c);
        for tag in rest[open + 1..close].split('\\').filter(|t| !t.is_empty()) {
            match tag {
                "i1" => cur.italic = true,
                "i0" => cur.italic = false,
                "b1" => cur.bold = true,
                "b0" => cur.bold = false,
                "u1" => cur.underline = true,
                "u0" => cur.underline = false,
                "r" => cur = style.span.clone(),
                t if t.starts_with("an") => alignment = t[2..].parse().unwrap_or(alignment),
                t if t.starts_with('a') && t[1..].parse::<u8>().is_ok() => {
                    // Legacy SSA alignment: 1–3 bottom, 5–7 top, 9–11 middle.
                    let a: u8 = t[1..].parse().unwrap_or(2);
                    alignment = match a {
                        1..=3 => a,
                        5..=7 => a + 2,
                        9..=11 => a - 5,
                        _ => alignment,
                    };
                }
                t if t.starts_with("1c") || t.starts_with('c') => {
                    cur.colour = ass_colour(t.trim_start_matches('1').trim_start_matches('c'));
                }
                _ => {}
            }
        }
        rest = &rest[(close + 1).min(rest.len())..];
    }
    push(&mut lines, &cur, rest);
    lines.retain(|l| !l.is_empty());

    let h_align = match alignment % 3 {
        1 => HAlign::Left,
        0 => HAlign::Right,
        _ => HAlign::Center,
    };
    let n = lines.len();
    let (v_align, base) = match alignment {
        7..=9 => (VAlign::Top, DEFAULT_BOTTOM),
        4..=6 => (VAlign::Center, 0.0),
        _ => (VAlign::Bottom, DEFAULT_BOTTOM),
    };
    lines
        .into_iter()
        .enumerate()
        .map(|(i, spans)| {
            // Top: first line at the top, going down. Bottom: last line at the bottom, going
            // up. Centre: the block centred.
            let k = match v_align {
                VAlign::Bottom => (n - 1 - i) as f64,
                VAlign::Top => i as f64,
                VAlign::Center => i as f64 - (n - 1) as f64 / 2.0,
            };
            Line {
                spans,
                v_align,
                v_position: base + k * LINE_STEP,
                h_align,
                h_position: 0.0,
            }
        })
        .collect()
}

/// `&HAABBGGRR` / `&HBBGGRR&` / decimal → RGB.
fn ass_colour(v: &str) -> Option<[u8; 3]> {
    let v = v
        .trim()
        .trim_start_matches('&')
        .trim_start_matches(['H', 'h'])
        .trim_end_matches('&');
    let n = u32::from_str_radix(v, 16).ok().or_else(|| v.parse().ok())?;
    Some([
        (n & 0xFF) as u8,
        ((n >> 8) & 0xFF) as u8,
        ((n >> 16) & 0xFF) as u8,
    ])
}

/// `H:MM:SS.cc`
fn time(s: &str) -> Option<f64> {
    let mut p = s.trim().split(':');
    let (h, m, sec) = (p.next()?, p.next()?, p.next()?);
    Some(
        h.parse::<f64>().ok()? * 3600.0
            + m.parse::<f64>().ok()? * 60.0
            + sec.parse::<f64>().ok()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASS: &str = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\nStyle: Sign,Arial,20,&H0000FFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,2,2,8,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,Hello, {\\i1}world{\\i0}\\Nsecond\nDialogue: 0,0:00:04.00,0:00:05.00,Sign,,0,0,0,,{\\an7}TOP LEFT\n";

    #[test]
    fn parses_styles_events_and_overrides() {
        let s = parse(ASS).unwrap();
        assert_eq!(s.entries.len(), 2);
        let e = &s.entries[0];
        assert_eq!((e.start, e.end), (1.0, 3.5));
        assert_eq!(e.lines.len(), 2);
        assert_eq!(e.lines[0].text(), "Hello, world");
        assert!(e.lines[0].spans[1].italic && !e.lines[0].spans[0].italic);
        assert_eq!(e.lines[0].spans[0].colour, Some([255, 255, 255]));
        assert!(e.lines[0].v_position > e.lines[1].v_position);
        let sign = &s.entries[1].lines[0];
        assert_eq!((sign.v_align, sign.h_align), (VAlign::Top, HAlign::Left));
        assert!(sign.spans[0].bold);
        assert_eq!(sign.spans[0].colour, Some([255, 255, 0]));
    }
}
