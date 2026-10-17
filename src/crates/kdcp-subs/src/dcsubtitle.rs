//! DCP subtitle XML import: SMPTE ST 428-7 `SubtitleReel` (times in editable units at
//! `TimeCodeRate`) and Interop `DCSubtitle` (times in 4 ms ticks). Text subtitles only; image
//! (PNG) subtitles are skipped.

use roxmltree::{Document, Node};

use crate::{Error, HAlign, Line, Result, Span, Subtitle, Subtitles, VAlign, parse_colour};

pub(crate) fn parse(text: &str) -> Result<Subtitles> {
    let doc = Document::parse(text).map_err(|e| Error::Xml(e.to_string()))?;
    let root = doc.root_element();
    let smpte = root.tag_name().name() == "SubtitleReel";
    if !smpte && root.tag_name().name() != "DCSubtitle" {
        return Err(Error::Xml(format!(
            "root element is <{}>, not SubtitleReel or DCSubtitle",
            root.tag_name().name()
        )));
    }
    let child_text = |name: &str| {
        root.children()
            .find(|n| n.tag_name().name() == name)
            .and_then(|n| n.text())
            .map(|t| t.trim().to_string())
    };
    let rate: f64 = child_text("TimeCodeRate")
        .and_then(|r| r.parse().ok())
        .unwrap_or(24.0);
    let mut entries = Vec::new();
    walk(root, &Span::default(), smpte, rate, &mut entries);
    Ok(Subtitles {
        language: child_text("Language"),
        entries,
    }
    .normalised())
}

/// Font attributes applied on top of `base` (they nest).
fn font_style(n: Node, base: &Span) -> Span {
    let mut s = base.clone();
    let attr = |name: &str| {
        n.attributes()
            .find(|a| a.name().eq_ignore_ascii_case(name))
            .map(|a| a.value())
    };
    if let Some(v) = attr("Italic") {
        s.italic = v == "yes";
    }
    if let Some(v) = attr("Weight") {
        s.bold = v == "bold";
    }
    if let Some(v) = attr("Underline") {
        s.underline = v == "yes";
    }
    if let Some(v) = attr("Color") {
        // AARRGGBB (SMPTE and Interop).
        let rgb = if v.len() == 8 { &v[2..] } else { v };
        if let Some(c) = parse_colour(rgb).filter(|c| *c != [255, 255, 255]) {
            s.colour = Some(c);
        } else {
            s.colour = None;
        }
    }
    s
}

fn walk(n: Node, style: &Span, smpte: bool, rate: f64, out: &mut Vec<Subtitle>) {
    for c in n.children().filter(Node::is_element) {
        match c.tag_name().name() {
            "Font" => walk(c, &font_style(c, style), smpte, rate, out),
            "SubtitleList" => walk(c, style, smpte, rate, out),
            "Subtitle" => {
                let attr = |name: &str| {
                    c.attributes()
                        .find(|a| a.name().eq_ignore_ascii_case(name))
                        .map(|a| a.value())
                };
                let (Some(t_in), Some(t_out)) = (attr("TimeIn"), attr("TimeOut")) else {
                    continue;
                };
                let (Some(start), Some(end)) = (time(t_in, smpte, rate), time(t_out, smpte, rate))
                else {
                    continue;
                };
                let lines: Vec<Line> = c
                    .descendants()
                    .filter(|t| t.tag_name().name() == "Text")
                    .map(|t| text_line(t, &inherited(t, c, style)))
                    .collect();
                if !lines.is_empty() {
                    out.push(Subtitle {
                        start,
                        end,
                        lines,
                        fade_in: 0.0,
                        fade_out: 0.0,
                    });
                }
            }
            _ => {}
        }
    }
}

/// The style in effect at `text`: `base` plus any `Font` between the Subtitle and the Text.
fn inherited(text: Node, subtitle: Node, base: &Span) -> Span {
    let mut chain: Vec<Node> = text
        .ancestors()
        .skip(1)
        .take_while(|a| *a != subtitle)
        .filter(|a| a.tag_name().name() == "Font")
        .collect();
    chain.reverse();
    chain
        .into_iter()
        .fold(base.clone(), |s, f| font_style(f, &s))
}

fn text_line(t: Node, style: &Span) -> Line {
    let attr = |name: &str| {
        t.attributes()
            .find(|a| a.name().eq_ignore_ascii_case(name))
            .map(|a| a.value())
    };
    let v_align = match attr("Valign") {
        Some("top") => VAlign::Top,
        Some("center") => VAlign::Center,
        _ => VAlign::Bottom,
    };
    let h_align = match attr("Halign") {
        Some("left") => HAlign::Left,
        Some("right") => HAlign::Right,
        _ => HAlign::Center,
    };
    let pct = |name: &str| {
        attr(name)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 100.0
    };
    let mut spans = Vec::new();
    collect_spans(t, style, &mut spans);
    Line {
        spans,
        v_align,
        v_position: pct("Vposition"),
        h_align,
        h_position: pct("Hposition"),
    }
}

fn collect_spans(n: Node, style: &Span, out: &mut Vec<Span>) {
    for c in n.children() {
        if c.is_text() {
            let t = c.text().unwrap_or("").replace(['\n', '\r'], "");
            if !t.is_empty() {
                out.push(Span {
                    text: t,
                    ..style.clone()
                });
            }
        } else if c.tag_name().name() == "Font" {
            collect_spans(c, &font_style(c, style), out);
        } else if c.tag_name().name() == "Space" {
            out.push(Span {
                text: " ".into(),
                ..style.clone()
            });
        }
    }
}

/// SMPTE `HH:MM:SS:EE` (EE editable units at `rate`); Interop `HH:MM:SS:TTT` (TTT 4 ms ticks)
/// or `HH:MM:SS.sss`.
fn time(s: &str, smpte: bool, rate: f64) -> Option<f64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    let num = |i: usize| parts.get(i).and_then(|p| p.parse::<f64>().ok());
    let hms = num(0)? * 3600.0 + num(1)? * 60.0;
    if parts.len() == 3 {
        return Some(hms + num(2)?);
    }
    let sec = num(2)?;
    let last = num(3)?;
    let frac = if smpte { last / rate } else { last / 250.0 };
    Some(hms + sec + frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smpte_and_interop() {
        let smpte = r#"<?xml version="1.0"?>
<SubtitleReel xmlns="http://www.smpte-ra.org/schemas/428-7/2010/DCST">
  <Id>urn:uuid:00000000-0000-0000-0000-000000000000</Id>
  <Language>fr</Language><EditRate>25 1</EditRate><TimeCodeRate>25</TimeCodeRate>
  <SubtitleList>
    <Font ID="f" Color="FFFFFFFF" Size="42">
      <Subtitle SpotNumber="1" TimeIn="00:00:05:00" TimeOut="00:00:06:12">
        <Text Valign="bottom" Vposition="15">Bonjour <Font Italic="yes">le monde</Font></Text>
        <Font Weight="bold"><Text Valign="bottom" Vposition="8">ligne</Text></Font>
      </Subtitle>
    </Font>
  </SubtitleList>
</SubtitleReel>"#;
        let s = parse(smpte).unwrap();
        assert_eq!(s.language.as_deref(), Some("fr"));
        let e = &s.entries[0];
        assert_eq!((e.start, e.end), (5.0, 6.48));
        assert_eq!(e.lines[0].text(), "Bonjour le monde");
        assert!(e.lines[0].spans[1].italic);
        assert!((e.lines[0].v_position - 0.15).abs() < 1e-12);
        assert!(e.lines[1].spans[0].bold);

        let interop = r#"<DCSubtitle Version="1.0"><Language>English</Language>
  <Font Id="Arial" Italic="no">
    <Subtitle SpotNumber="1" TimeIn="00:00:01:125" TimeOut="00:00:02:000">
      <Text VAlign="top" VPosition="10" HAlign="left">Hi</Text>
    </Subtitle>
  </Font></DCSubtitle>"#;
        let s = parse(interop).unwrap();
        let e = &s.entries[0];
        assert_eq!((e.start, e.end), (1.5, 2.0));
        assert_eq!(
            (e.lines[0].v_align, e.lines[0].h_align),
            (VAlign::Top, HAlign::Left)
        );
    }
}
