//! SubRip (`.srt`): numbered blocks with `HH:MM:SS,mmm --> HH:MM:SS,mmm` and text lines with
//! `<i>`/`<b>`/`<u>`/`<font color>` tags. Lines are stacked from the bottom.

use crate::{Error, HAlign, Result, Subtitle, Subtitles, parse_tags, stack_bottom};

pub(crate) fn parse(text: &str) -> Result<Subtitles> {
    let mut entries = Vec::new();
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut i = 0;
    while i < lines.len() {
        // Find the timing line (the index line before it is optional in practice).
        let Some(arrow) = lines[i].find("-->") else {
            i += 1;
            continue;
        };
        let err = |m: &str| Error::Parse {
            format: "SRT",
            line: i + 1,
            message: m.into(),
        };
        let start = time(lines[i][..arrow].trim()).ok_or_else(|| err("bad start time"))?;
        let end_field = lines[i][arrow + 3..]
            .split_whitespace()
            .next()
            .unwrap_or("");
        let end = time(end_field).ok_or_else(|| err("bad end time"))?;
        i += 1;
        let mut text_lines = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() {
            text_lines.push(parse_tags(lines[i]));
            i += 1;
        }
        entries.push(Subtitle {
            start,
            end,
            lines: stack_bottom(text_lines, HAlign::Center),
            fade_in: 0.0,
            fade_out: 0.0,
        });
    }
    Ok(Subtitles {
        language: None,
        entries,
    }
    .normalised())
}

/// `HH:MM:SS,mmm` (also with `.`; hours may be any width).
fn time(s: &str) -> Option<f64> {
    let s = s.replace(',', ".");
    let mut parts = s.split(':');
    let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
    Some(
        h.trim().parse::<f64>().ok()? * 3600.0
            + m.parse::<f64>().ok()? * 60.0
            + sec.parse::<f64>().ok()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VAlign;

    #[test]
    fn parses_blocks_styles_and_stacking() {
        let srt = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\nHello <i>there</i>\r\nsecond line\r\n\r\n2\n00:00:04.000 --> 00:00:05,000 X1:10\nbye\n";
        let s = parse(srt.trim_start_matches('\u{feff}')).unwrap();
        assert_eq!(s.entries.len(), 2);
        let e = &s.entries[0];
        assert_eq!((e.start, e.end), (1.0, 2.5));
        assert_eq!(e.lines.len(), 2);
        assert_eq!(e.lines[0].text(), "Hello there");
        assert!(e.lines[0].spans[1].italic);
        assert_eq!(e.lines[1].v_align, VAlign::Bottom);
        assert!(
            e.lines[0].v_position > e.lines[1].v_position,
            "first line above the second"
        );
        assert_eq!(s.entries[1].lines[0].text(), "bye");
    }
}
