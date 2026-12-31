//! SMPTE ST 428-7 subtitle XML (the document a timed-text MXF wraps), with the Bv2.1 choices
//! libdcp/DCP-o-matic make: `StartTime` 00:00:00:00, a `Language`, one `LoadFont`, times in
//! frames at the DCP rate, one `Font` per span style.

use kdcp_core::{FrameRate, Timestamp, Uuid};

use crate::{HAlign, Span, Subtitles, VAlign};

pub const SMPTE_SUBTITLE_NS: &str = "http://www.smpte-ra.org/schemas/428-7/2010/DCST";

pub struct SmpteOptions<'a> {
    /// The document Id; the timed-text MXF's resource id must match it.
    pub id: Uuid,
    pub content_title: &'a str,
    pub annotation: Option<&'a str>,
    pub issue_date: Timestamp,
    pub reel_number: u32,
    /// RFC 5646, e.g. `en`.
    pub language: &'a str,
    pub frame_rate: FrameRate,
    /// The id that `LoadFont` gives the font, and the font resource's UUID in the MXF.
    pub font_id: &'a str,
    pub font_uuid: Uuid,
    /// Font size in points (DCP convention: 792 points = picture height). 42 by default.
    pub size: u32,
    /// The reel's length in seconds (for the placeholder in an empty reel).
    pub reel_duration: f64,
}

/// Writes `subs` (times relative to the reel start) as a ST 428-7 document.
pub fn write_smpte(subs: &Subtitles, o: &SmpteOptions) -> String {
    let fps = o.frame_rate.fps() as f64;
    let tc = |t: f64| {
        let frames = (t * fps).round().max(0.0) as u64;
        let f = fps as u64;
        let s = frames / f;
        format!(
            "{:02}:{:02}:{:02}:{:02}",
            s / 3600,
            s / 60 % 60,
            s % 60,
            frames % f
        )
    };
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    x += &format!("<SubtitleReel xmlns=\"{SMPTE_SUBTITLE_NS}\">\n");
    let leaf = |x: &mut String, tag: &str, v: &str| {
        x.push_str(&format!("  <{tag}>{}</{tag}>\n", esc(v)));
    };
    leaf(&mut x, "Id", &format!("urn:uuid:{}", o.id));
    leaf(&mut x, "ContentTitleText", o.content_title);
    if let Some(a) = o.annotation {
        leaf(&mut x, "AnnotationText", a);
    }
    // Plain local date-time: dcpverify flags zone offsets here (even DCP-o-matic's own).
    let (y, mo, d, h, mi, sec) = o.issue_date.to_utc();
    leaf(
        &mut x,
        "IssueDate",
        &format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{sec:02}"),
    );
    leaf(&mut x, "ReelNumber", &o.reel_number.to_string());
    leaf(&mut x, "Language", o.language);
    leaf(&mut x, "EditRate", &format!("{} 1", o.frame_rate.fps()));
    leaf(&mut x, "TimeCodeRate", &o.frame_rate.fps().to_string());
    leaf(&mut x, "StartTime", "00:00:00:00");
    x += &format!(
        "  <LoadFont ID=\"{}\">urn:uuid:{}</LoadFont>\n",
        esc(o.font_id),
        o.font_uuid
    );
    x += "  <SubtitleList>\n";
    x += &format!(
        "    <Font ID=\"{}\" Color=\"FFFFFFFF\" Effect=\"border\" EffectColor=\"FF000000\" Italic=\"no\" Script=\"normal\" Size=\"{}\" Underline=\"no\" Weight=\"normal\">\n",
        esc(o.font_id),
        o.size
    );
    // The schema needs at least one Subtitle: an empty reel gets one blank subtitle.
    if subs.entries.is_empty() {
        x += &format!(
            "      <Subtitle SpotNumber=\"1\" TimeIn=\"{}\" TimeOut=\"{}\" FadeUpTime=\"00:00:00:00\" FadeDownTime=\"00:00:00:00\">\n        <Text Valign=\"bottom\" Vposition=\"8\"> </Text>\n      </Subtitle>\n",
            tc(crate::blank_span(o.reel_duration).0),
            tc(crate::blank_span(o.reel_duration).1)
        );
    }
    for (i, s) in subs.entries.iter().enumerate() {
        x += &format!(
            "      <Subtitle SpotNumber=\"{}\" TimeIn=\"{}\" TimeOut=\"{}\" FadeUpTime=\"{}\" FadeDownTime=\"{}\">\n",
            i + 1,
            tc(s.start),
            tc(s.end),
            tc(s.fade_in),
            tc(s.fade_out)
        );
        for line in &s.lines {
            let valign = match line.v_align {
                VAlign::Top => "top",
                VAlign::Center => "center",
                VAlign::Bottom => "bottom",
            };
            let halign = match line.h_align {
                HAlign::Left => "left",
                HAlign::Center => "center",
                HAlign::Right => "right",
            };
            x += &format!(
                "        <Text Halign=\"{halign}\" Hposition=\"{}\" Valign=\"{valign}\" Vposition=\"{}\" Direction=\"ltr\">",
                pct(line.h_position),
                pct(line.v_position)
            );
            for span in &line.spans {
                x += &span_xml(span);
            }
            x += "</Text>\n";
        }
        x += "      </Subtitle>\n";
    }
    x += "    </Font>\n  </SubtitleList>\n</SubtitleReel>\n";
    x
}

pub struct InteropOptions<'a> {
    pub id: Uuid,
    pub movie_title: &'a str,
    pub reel_number: u32,
    /// A language name, e.g. `English` (Interop has no RFC 5646 codes).
    pub language: &'a str,
    pub frame_rate: FrameRate,
    /// The `Id` of the font, and the file name `LoadFont` points at (next to the XML).
    pub font_id: &'a str,
    pub font_uri: &'a str,
    pub size: u32,
    pub reel_duration: f64,
}

/// Writes `subs` (times relative to the reel start) as an Interop `DCSubtitle` document
/// (times `HH:MM:SS:TTT` in 4 ms ticks).
pub fn write_interop(subs: &Subtitles, o: &InteropOptions) -> String {
    let tc = |t: f64| {
        let ticks = (t * 250.0).round().max(0.0) as u64;
        let s = ticks / 250;
        format!(
            "{:02}:{:02}:{:02}:{:03}",
            s / 3600,
            s / 60 % 60,
            s % 60,
            ticks % 250
        )
    };
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    x += "<DCSubtitle Version=\"1.0\">\n";
    x += &format!("  <SubtitleID>{}</SubtitleID>\n", o.id);
    x += &format!("  <MovieTitle>{}</MovieTitle>\n", esc(o.movie_title));
    x += &format!("  <ReelNumber>{}</ReelNumber>\n", o.reel_number);
    x += &format!("  <Language>{}</Language>\n", esc(o.language));
    x += &format!(
        "  <LoadFont Id=\"{}\" URI=\"{}\"/>\n",
        esc(o.font_id),
        esc(o.font_uri)
    );
    x += &format!(
        "  <Font Id=\"{}\" Color=\"FFFFFFFF\" Effect=\"border\" EffectColor=\"FF000000\" Italic=\"no\" Size=\"{}\" Weight=\"normal\">\n",
        esc(o.font_id),
        o.size
    );
    if subs.entries.is_empty() {
        x += &format!(
            "    <Subtitle SpotNumber=\"1\" TimeIn=\"{}\" TimeOut=\"{}\" FadeUpTime=\"0\" FadeDownTime=\"0\">\n      <Text VAlign=\"bottom\" VPosition=\"8\"> </Text>\n    </Subtitle>\n",
            tc(crate::blank_span(o.reel_duration).0),
            tc(crate::blank_span(o.reel_duration).1)
        );
    }
    for (i, s) in subs.entries.iter().enumerate() {
        x += &format!(
            "    <Subtitle SpotNumber=\"{}\" TimeIn=\"{}\" TimeOut=\"{}\" FadeUpTime=\"{}\" FadeDownTime=\"{}\">\n",
            i + 1,
            tc(s.start),
            tc(s.end),
            (s.fade_in * 250.0).round().max(0.0) as u64,
            (s.fade_out * 250.0).round().max(0.0) as u64
        );
        for line in &s.lines {
            let valign = match line.v_align {
                VAlign::Top => "top",
                VAlign::Center => "center",
                VAlign::Bottom => "bottom",
            };
            let halign = match line.h_align {
                HAlign::Left => "left",
                HAlign::Center => "center",
                HAlign::Right => "right",
            };
            x += &format!(
                "      <Text HAlign=\"{halign}\" HPosition=\"{}\" VAlign=\"{valign}\" VPosition=\"{}\" Direction=\"horizontal\">",
                pct(line.h_position),
                pct(line.v_position)
            );
            for span in &line.spans {
                // The Interop schema has no underline.
                x += &span_xml(&Span {
                    underline: false,
                    ..span.clone()
                });
            }
            x += "</Text>\n";
        }
        x += "    </Subtitle>\n";
    }
    x += "  </Font>\n</DCSubtitle>\n";
    x
}

/// A percentage with at most one decimal (libdcp writes integers or one decimal).
fn pct(f: f64) -> String {
    let v = (f * 1000.0).round() / 10.0;
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v:.1}")
    }
}

fn span_xml(s: &Span) -> String {
    let text = esc(&s.text);
    if !s.italic && !s.bold && !s.underline && s.colour.is_none() {
        return text;
    }
    let mut attrs = String::new();
    if s.italic {
        attrs += " Italic=\"yes\"";
    }
    if s.bold {
        attrs += " Weight=\"bold\"";
    }
    if s.underline {
        attrs += " Underline=\"yes\"";
    }
    if let Some([r, g, b]) = s.colour {
        attrs += &format!(" Color=\"FF{r:02X}{g:02X}{b:02X}\"");
    }
    format!("<Font{attrs}>{text}</Font>")
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    #[test]
    fn fades_are_written_and_clamped() {
        let subs = Subtitles::load_str_srt(
            "1\n00:00:01,000 --> 00:00:03,000\nHi\n\n2\n00:00:05,000 --> 00:00:05,500\nShort\n",
        )
        .with_fades(0.5, 0.5);
        // The short subtitle's fades are limited to half its length each.
        assert_eq!(subs.entries[1].fade_in, 0.25);
        let o = SmpteOptions {
            id: Uuid::nil(),
            content_title: "t",
            annotation: None,
            issue_date: Timestamp::now(),
            reel_number: 1,
            language: "en",
            frame_rate: FrameRate::FPS_24,
            font_id: "f",
            font_uuid: Uuid::nil(),
            size: 42,
            reel_duration: 10.0,
        };
        let xml = write_smpte(&subs, &o);
        assert!(
            xml.contains("FadeUpTime=\"00:00:00:12\" FadeDownTime=\"00:00:00:12\""),
            "{xml}"
        );
        let iop = write_interop(
            &subs,
            &InteropOptions {
                id: Uuid::nil(),
                movie_title: "t",
                reel_number: 1,
                language: "English",
                frame_rate: FrameRate::FPS_24,
                font_id: "f",
                font_uri: "f.ttf",
                size: 42,
                reel_duration: 10.0,
            },
        );
        assert!(
            iop.contains("FadeUpTime=\"125\" FadeDownTime=\"125\""),
            "{iop}"
        );
        let e = &subs.entries[0];
        assert_eq!(e.opacity_at(1.0), 0.0);
        assert!((e.opacity_at(1.25) - 0.5).abs() < 1e-9);
        assert_eq!(e.opacity_at(2.0), 1.0);
        assert!((e.opacity_at(2.75) - 0.5).abs() < 1e-9);
    }

    use super::*;
    use crate::{Subtitle, parse_tags, stack_bottom};

    #[test]
    fn interop_round_trip() {
        let subs = Subtitles {
            language: None,
            entries: vec![Subtitle {
                start: 4.5,
                end: 6.002,
                lines: stack_bottom(vec![parse_tags("A <i>b</i>")], HAlign::Center),
                fade_in: 0.0,
                fade_out: 0.0,
            }],
        };
        let xml = write_interop(
            &subs,
            &InteropOptions {
                id: Uuid::nil(),
                movie_title: "T",
                reel_number: 1,
                language: "English",
                frame_rate: FrameRate::FPS_24,
                font_id: "theFont",
                font_uri: "font.ttf",
                size: 42,
                reel_duration: 10.0,
            },
        );
        assert!(
            xml.contains("TimeIn=\"00:00:04:125\" TimeOut=\"00:00:06:001\""),
            "{xml}"
        );
        let back = crate::dcsubtitle::parse(&xml).unwrap();
        assert_eq!(back.entries[0].lines[0].text(), "A b");
        assert_eq!(back.entries[0].start, 4.5);
    }

    #[test]
    fn writes_and_reads_back() {
        let subs = Subtitles {
            language: None,
            entries: vec![Subtitle {
                start: 4.5,
                end: 6.0,
                lines: stack_bottom(
                    vec![parse_tags("A & <i>b</i>"), parse_tags("c")],
                    HAlign::Center,
                ),
                fade_in: 0.0,
                fade_out: 0.0,
            }],
        };
        let xml = write_smpte(
            &subs,
            &SmpteOptions {
                id: Uuid::nil(),
                content_title: "T",
                annotation: None,
                issue_date: Timestamp::from_utc(2026, 10, 9, 0, 0, 0),
                reel_number: 1,
                language: "en",
                frame_rate: FrameRate::FPS_24,
                font_id: "font",
                font_uuid: Uuid::nil(),
                size: 42,
                reel_duration: 10.0,
            },
        );
        assert!(
            xml.contains("TimeIn=\"00:00:04:12\" TimeOut=\"00:00:06:00\""),
            "{xml}"
        );
        assert!(xml.contains("A &amp; <Font Italic=\"yes\">b</Font>"));
        assert!(xml.contains("Vposition=\"14.5\"") && xml.contains("Vposition=\"8\""));
        let back = crate::dcsubtitle::parse(&xml).unwrap();
        assert_eq!(back.language.as_deref(), Some("en"));
        assert_eq!(back.entries[0].lines[0].text(), "A & b");
        assert_eq!((back.entries[0].start, back.entries[0].end), (4.5, 6.0));
    }
}
