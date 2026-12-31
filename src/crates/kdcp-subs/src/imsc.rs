//! IMSC1 text (W3C TTML Profiles for Internet Media Subtitles and Captions, Text Profile): the
//! subtitle document of an IMF timed-text track file.
//!
//! - Times count in frames at the track's exact rate, from the start of the document.
//! - Lines that KDCP positions one by one become one region per group with the same anchor. The
//!   lines flow inside it, so a player with a wider font still doesn't overlap them.
//! - Fades are left out: IMSC1 has no gradual opacity.

use std::fmt::Write;

use crate::{HAlign, LINE_STEP, Line, Span, Subtitles, VAlign};

/// The namespace of a timed-text track file that holds an IMSC1 text document.
pub const IMSC1_TEXT_NS: &str = "http://www.w3.org/ns/ttml/profile/imsc1/text";

/// Points in a picture height (the DCP convention for font sizes).
const POINTS: f64 = 792.0;

pub struct Imsc1Options<'a> {
    /// RFC 5646.
    pub language: &'a str,
    pub title: &'a str,
    /// Numerator and denominator, e.g. (24000, 1001).
    pub edit_rate: (u32, u32),
    /// The picture's size.
    pub size: (u32, u32),
    /// Font size in points (792 = picture height).
    pub font_size: u32,
}

/// A place where lines are shown.
#[derive(Clone, Debug, PartialEq)]
struct Region {
    /// x, y, width and height in pixels.
    area: [u32; 4],
    display: &'static str,
    align: &'static str,
}

impl Region {
    /// The region of lines that share an anchor.
    fn new(lines: &[&Line], (w, h): (u32, u32)) -> Region {
        let (first, w, h) = (lines[0], f64::from(w), f64::from(h));
        let px = |v: f64, max: f64| v.round().clamp(0.0, max) as u32;
        let nearest = lines
            .iter()
            .map(|l| l.v_position)
            .fold(f64::INFINITY, f64::min)
            .clamp(0.0, 0.95);
        let (top, bottom, display) = match first.v_align {
            VAlign::Top => (nearest, 1.0, "before"),
            VAlign::Bottom => (0.0, 1.0 - nearest, "after"),
            // Offsets count upwards from the middle; the region is centred on their mean.
            VAlign::Center => {
                let mean = lines.iter().map(|l| l.v_position).sum::<f64>() / lines.len() as f64;
                let c = (0.5 - mean).clamp(0.05, 0.95);
                let half = c.min(1.0 - c);
                (c - half, c + half, "center")
            }
        };
        let offset = first.h_position.clamp(-0.45, 0.45);
        let (left, right, align) = match first.h_align {
            HAlign::Left => (offset.max(0.0), 1.0, "start"),
            HAlign::Right => (0.0, 1.0 - offset.max(0.0), "end"),
            HAlign::Center => (
                (2.0 * offset).max(0.0),
                1.0 + (2.0 * offset).min(0.0),
                "center",
            ),
        };
        let (x0, x1) = (px(left * w, w), px(right * w, w));
        let (y0, y1) = (px(top * h, h), px(bottom * h, h));
        Region {
            area: [x0, y0, x1 - x0, y1 - y0],
            display,
            align,
        }
    }
}

/// Lines of one subtitle that share an anchor, in reading order.
fn groups(lines: &[Line]) -> Vec<Vec<&Line>> {
    let mut out: Vec<Vec<&Line>> = Vec::new();
    for l in lines.iter().filter(|l| !l.text().trim().is_empty()) {
        let same = |o: &Line| {
            o.v_align == l.v_align && o.h_align == l.h_align && o.h_position == l.h_position
        };
        match out.iter_mut().find(|g| same(g[0])) {
            Some(g) => g.push(l),
            None => out.push(vec![l]),
        }
    }
    for g in &mut out {
        // Top down: offsets from the top grow downwards, the others upwards.
        g.sort_by(|a, b| match a.v_align {
            VAlign::Top => a.v_position.total_cmp(&b.v_position),
            _ => b.v_position.total_cmp(&a.v_position),
        });
    }
    out
}

/// Writes `subs` (times relative to the start of the track file).
pub fn write_imsc1(subs: &Subtitles, o: &Imsc1Options) -> String {
    let (num, den) = o.edit_rate;
    let rate = f64::from(num) / f64::from(den);
    let frame = |t: f64| (t * rate).round().max(0.0) as u64;
    // The nominal rate and what to multiply it by: 24 × 1000/1001.
    let nominal = num.div_ceil(den);
    let (w, h) = o.size;
    let px = |points: f64| (points / POINTS * f64::from(h)).round() as u32;

    let mut regions: Vec<Region> = Vec::new();
    let mut body = String::new();
    let entries = subs
        .entries
        .iter()
        .filter(|s| frame(s.end) > frame(s.start));
    for (i, s) in entries.enumerate() {
        for (g, lines) in groups(&s.lines).iter().enumerate() {
            let region = Region::new(lines, o.size);
            let r = regions
                .iter()
                .position(|x| *x == region)
                .unwrap_or_else(|| {
                    regions.push(region);
                    regions.len() - 1
                });
            write!(
                body,
                "      <p xml:id=\"s{}_{}\" region=\"r{}\" begin=\"{}f\" end=\"{}f\">",
                i + 1,
                g + 1,
                r + 1,
                frame(s.start),
                frame(s.end)
            )
            .expect("string");
            for (n, l) in lines.iter().enumerate() {
                if n > 0 {
                    body += "<br/>";
                }
                l.spans.iter().for_each(|s| span(&mut body, s));
            }
            body += "</p>\n";
        }
    }

    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    write!(
        x,
        "<tt xmlns=\"http://www.w3.org/ns/ttml\" xmlns:ttp=\"http://www.w3.org/ns/ttml#parameter\" \
         xmlns:tts=\"http://www.w3.org/ns/ttml#styling\" \
         xmlns:ttm=\"http://www.w3.org/ns/ttml#metadata\" xml:lang=\"{}\" \
         ttp:profile=\"{IMSC1_TEXT_NS}\" ttp:timeBase=\"media\" ttp:frameRate=\"{nominal}\"",
        esc(o.language)
    )
    .expect("string");
    if den != 1 {
        x += " ttp:frameRateMultiplier=\"1000 1001\"";
    }
    write!(
        x,
        " tts:extent=\"{w}px {h}px\">\n  <head>\n    <metadata>\n      <ttm:title>{}</ttm:title>\n    \
         </metadata>\n    <styling>\n      <style xml:id=\"text\" \
         tts:fontFamily=\"proportionalSansSerif\" tts:fontSize=\"{}px\" tts:lineHeight=\"{}px\" \
         tts:color=\"#ffffffff\" tts:textOutline=\"#000000ff {}px\"/>\n    </styling>\n    \
         <layout>\n",
        esc(o.title),
        px(f64::from(o.font_size)),
        px(LINE_STEP * POINTS * f64::from(o.font_size) / 42.0),
        px(f64::from(o.font_size) * 0.06).max(1),
    )
    .expect("string");
    for (i, r) in regions.iter().enumerate() {
        let [left, top, width, height] = r.area;
        writeln!(
            x,
            "      <region xml:id=\"r{}\" tts:origin=\"{left}px {top}px\" \
             tts:extent=\"{width}px {height}px\" tts:displayAlign=\"{}\" tts:textAlign=\"{}\" \
             tts:showBackground=\"whenActive\"/>",
            i + 1,
            r.display,
            r.align
        )
        .expect("string");
    }
    x += "    </layout>\n  </head>\n";
    // No subtitles here: an empty body is a valid document.
    if body.is_empty() {
        x += "  <body/>\n</tt>\n";
    } else {
        write!(
            x,
            "  <body style=\"text\">\n    <div>\n{body}    </div>\n  </body>\n</tt>\n"
        )
        .expect("string");
    }
    x
}

fn span(out: &mut String, s: &Span) {
    let mut style = String::new();
    if s.italic {
        style += " tts:fontStyle=\"italic\"";
    }
    if s.bold {
        style += " tts:fontWeight=\"bold\"";
    }
    if s.underline {
        style += " tts:textDecoration=\"underline\"";
    }
    if let Some([r, g, b]) = s.colour {
        write!(style, " tts:color=\"#{r:02x}{g:02x}{b:02x}ff\"").expect("string");
    }
    let text = esc(&s.text);
    if style.is_empty() {
        out.push_str(&text);
    } else {
        write!(out, "<span{style}>{text}</span>").expect("string");
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(edit_rate: (u32, u32)) -> Imsc1Options<'static> {
        Imsc1Options {
            language: "fr",
            title: "A & B",
            edit_rate,
            size: (1920, 1080),
            font_size: 42,
        }
    }

    #[test]
    fn times_are_frames_at_the_exact_rate() {
        let subs = Subtitles::load_str_srt(
            "1\n00:16:40,000 --> 00:16:42,000\nOne <i>two</i>\nthree & four\n",
        );
        let xml = write_imsc1(&subs, &options((24_000, 1001)));
        // 1000 s × 23.976 = 23976.02 frames.
        assert!(
            xml.contains("begin=\"23976f\" end=\"24024f\">One <span tts:fontStyle=\"italic\">two</span><br/>three &amp; four</p>"),
            "{xml}"
        );
        assert!(
            xml.contains("ttp:frameRate=\"24\" ttp:frameRateMultiplier=\"1000 1001\""),
            "{xml}"
        );
        let xml = write_imsc1(&subs, &options((25, 1)));
        assert!(
            xml.contains("begin=\"25000f\"") && !xml.contains("Multiplier"),
            "{xml}"
        );
    }

    #[test]
    fn lines_with_the_same_anchor_share_a_region() {
        let mut subs = Subtitles::load_str_srt(
            "1\n00:00:01,000 --> 00:00:02,000\nA\nB\n\n2\n00:00:03,000 --> 00:00:04,000\nC\n",
        );
        let xml = write_imsc1(&subs, &options((24, 1)));
        assert_eq!(xml.matches("<region ").count(), 1, "{xml}");
        // 8% up from the bottom.
        assert!(xml.contains("tts:origin=\"0px 0px\" tts:extent=\"1920px 994px\""));
        subs.entries[1].lines[0].v_align = VAlign::Top;
        let xml = write_imsc1(&subs, &options((24, 1)));
        assert_eq!(xml.matches("<region ").count(), 2, "{xml}");
        assert!(
            xml.contains(
                "tts:origin=\"0px 86px\" tts:extent=\"1920px 994px\" tts:displayAlign=\"before\""
            ),
            "{xml}"
        );
    }

    #[test]
    fn no_subtitles_make_an_empty_body() {
        let xml = write_imsc1(&Subtitles::default(), &options((24, 1)));
        assert!(xml.ends_with("<body/>\n</tt>\n"), "{xml}");
    }
}
