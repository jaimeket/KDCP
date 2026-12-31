//! Cutting and joining DCP subtitle XML (plan Phase 12): a new document for one reel, made from
//! windows of one or more existing documents. The XML is edited in place rather than rebuilt from
//! our subtitle model, so what the model doesn't hold (images, ruby, effects, positions per
//! span) survives.

use std::collections::HashMap;
use std::ops::Range;

use kdcp_core::Uuid;
use roxmltree::{Document, Node};

use crate::{Error, Result};

/// Part of a source document: `len` frames from frame `from` on, placed after the previous
/// piece.
pub struct SplicePiece<'a> {
    pub xml: &'a str,
    pub from: u64,
    pub len: u64,
    /// Interop: new names for `LoadFont` URIs (files that had to be renamed).
    pub renamed_fonts: HashMap<String, String>,
}

pub struct SpliceOptions {
    pub id: Uuid,
    pub reel_number: u32,
    /// The DCP's frame rate.
    pub fps: u32,
}

#[derive(Debug)]
pub struct Spliced {
    pub xml: String,
    /// Subtitles in the new document (0: it holds one blank subtitle, which the schema needs).
    pub subtitles: usize,
    /// Subtitles cut by an edge of a window.
    pub cut: usize,
    /// Remnants dropped because the cut left them shorter than 15 frames (Bv2.1's minimum).
    pub dropped: usize,
}

/// Bv2.1's shortest subtitle, in frames.
pub const MIN_FRAMES: u64 = 15;

/// One kept subtitle of a piece.
struct Event {
    /// Position in the output, in ticks.
    start: u64,
    end: u64,
    cut_start: bool,
    cut_end: bool,
    /// Its text and images, to recognise two halves of one subtitle.
    content: String,
}

/// Makes the subtitle document of one output reel.
pub fn splice_dcp_xml(pieces: &[SplicePiece], o: &SpliceOptions) -> Result<Spliced> {
    if pieces.is_empty() {
        return Err(Error::Xml("no subtitle documents to join".into()));
    }
    let texts: Vec<&str> = pieces
        .iter()
        .map(|p| p.xml.trim_start_matches('\u{feff}'))
        .collect();
    let docs: Vec<Document> = texts
        .iter()
        .map(|t| Document::parse(t).map_err(|e| Error::Xml(e.to_string())))
        .collect::<Result<_>>()?;
    let first = docs[0].root_element();
    let smpte = match first.tag_name().name() {
        "SubtitleReel" => true,
        "DCSubtitle" => false,
        other => {
            return Err(Error::Xml(format!(
                "root element is <{other}>, not SubtitleReel or DCSubtitle"
            )));
        }
    };
    let rate_of = |d: &Document| -> u64 {
        if !smpte {
            return 250;
        }
        child(d.root_element(), "TimeCodeRate")
            .and_then(|n| n.text())
            .and_then(|t| t.trim().parse().ok())
            .filter(|r| *r > 0)
            .unwrap_or(o.fps as u64)
    };
    let rate = rate_of(&docs[0]);
    let prefix = prefix_of(texts[0], first);
    for (d, t) in docs.iter().zip(&texts).skip(1) {
        let r = d.root_element();
        if r.tag_name() != first.tag_name() || prefix_of(t, r) != prefix || rate_of(d) != rate {
            return Err(Error::Xml(
                "the reels' subtitle documents use different schemas or time code rates and \
                 can't be joined"
                    .into(),
            ));
        }
    }
    let ticks = |frames: u64| (frames * rate + o.fps as u64 / 2) / o.fps as u64;
    let min_ticks = ticks(MIN_FRAMES);

    // 1. Which subtitles stay, and when.
    let (mut cut, mut dropped) = (0, 0);
    let mut kept: Vec<Vec<(Node, Event)>> = Vec::new();
    let mut at = 0;
    for ((p, d), t) in pieces.iter().zip(&docs).zip(&texts) {
        let (from, to, place) = (ticks(p.from), ticks(p.from + p.len), ticks(at));
        let mut events = Vec::new();
        for n in d
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Subtitle")
        {
            if is_blank(n) {
                continue; // the placeholder of an empty reel
            }
            let time = |name: &str| {
                attribute(n, name)
                    .and_then(|a| parse_time(a.value(), smpte, rate))
                    .ok_or_else(|| Error::Xml(format!("a Subtitle has no valid {name}")))
            };
            let (t_in, t_out) = (time("TimeIn")?, time("TimeOut")?);
            let (start, end) = (t_in.max(from), t_out.min(to));
            if end <= start {
                continue;
            }
            let (cut_start, cut_end) = (t_in < from, t_out > to);
            events.push((
                n,
                Event {
                    start: start - from + place,
                    end: end - from + place,
                    cut_start,
                    cut_end,
                    content: n
                        .children()
                        .filter(Node::is_element)
                        .map(|c| &t[c.range()])
                        .collect(),
                },
            ));
        }
        kept.push(events);
        at += p.len;
    }

    // 2. A subtitle that a reel boundary had split becomes one again.
    let mut joined: Vec<usize> = vec![0; kept.len()];
    for i in 1..kept.len() {
        let boundary = ticks(pieces[..i].iter().map(|p| p.len).sum());
        let (before, after) = kept.split_at_mut(i);
        let previous = before.last_mut().expect("i ≥ 1");
        after[0].retain(|(_, e)| {
            if e.start != boundary || e.cut_start {
                return true;
            }
            let twin = previous
                .iter_mut()
                .find(|(_, p)| p.end == boundary && !p.cut_end && p.content == e.content);
            match twin {
                Some((_, p)) => {
                    p.end = e.end;
                    p.cut_end = e.cut_end;
                    joined[i] += 1;
                    false
                }
                None => true,
            }
        });
    }
    for events in &mut kept {
        events.retain(|(_, e)| {
            let short = (e.cut_start || e.cut_end) && e.end - e.start < min_ticks;
            dropped += usize::from(short);
            cut += usize::from(!short && (e.cut_start || e.cut_end));
            !short
        });
    }

    // 3. Fonts: later documents' fonts join the first's, renamed when an id means another font.
    let mut fonts: Vec<(String, String)> = Vec::new();
    let mut font_ids: Vec<HashMap<String, String>> = Vec::new();
    let mut new_fonts: Vec<Vec<bool>> = Vec::new();
    for (i, (d, p)) in docs.iter().zip(pieces).enumerate() {
        let (mut ids, mut is_new) = (HashMap::new(), Vec::new());
        for n in load_fonts(d) {
            let id = attribute(n, "Id").map_or("", |a| a.value()).to_string();
            let source = font_source(n, smpte, &p.renamed_fonts);
            if let Some((have, _)) = fonts.iter().find(|f| f.0 == id && f.1 == source) {
                ids.insert(id, have.clone());
                is_new.push(i == 0);
                continue;
            }
            let mut new = id.clone();
            let mut k = 2;
            while fonts.iter().any(|f| f.0 == new) {
                new = format!("{id}_{k}");
                k += 1;
            }
            fonts.push((new.clone(), source));
            ids.insert(id, new);
            is_new.push(true);
        }
        font_ids.push(ids);
        new_fonts.push(is_new);
    }

    // 4. Edit each document's text.
    let total: usize = kept.iter().map(Vec::len).sum();
    let mut spot = 0;
    let mut out = String::new();
    let mut extra_fonts = String::new();
    let mut extra_lists = String::new();
    // Where, in the edited first document, the other documents' parts go.
    const FONT_MARK: &str = "\u{0}fonts\u{0}";
    const LIST_MARK: &str = "\u{0}list\u{0}";
    for (i, (d, t)) in docs.iter().zip(&texts).enumerate() {
        let root = d.root_element();
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for n in d
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Subtitle")
        {
            // The outermost Font that has nothing left goes as a whole.
            let has_kept = |f: Node| {
                f.descendants()
                    .any(|x| kept[i].iter().any(|(k, _)| k.id() == x.id()))
            };
            let Some((_, e)) = kept[i].iter().find(|(k, _)| k.id() == n.id()) else {
                let gone = n
                    .ancestors()
                    .take_while(|a| a.tag_name().name() == "Font" || a.id() == n.id())
                    .filter(|a| a.id() == n.id() || !has_kept(*a))
                    .last()
                    .unwrap_or(n);
                let range = gone.range();
                if !edits.iter().any(|(r, _)| *r == range) {
                    edits.push((range, String::new()));
                }
                continue;
            };
            spot += 1;
            set(&mut edits, n, "SpotNumber", &spot.to_string());
            set(&mut edits, n, "TimeIn", &format_time(e.start, smpte, rate));
            set(&mut edits, n, "TimeOut", &format_time(e.end, smpte, rate));
            // No second fade where the subtitle was cut.
            let zero = if smpte { "00:00:00:00" } else { "0" };
            if e.cut_start {
                set(&mut edits, n, "FadeUpTime", zero);
            }
            if e.cut_end {
                set(&mut edits, n, "FadeDownTime", zero);
            }
        }
        for n in d
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Font")
        {
            if let Some(a) = attribute(n, "Id")
                && let Some(new) = font_ids[i].get(a.value())
                && new != a.value()
                // Not inside something already removed.
                && !edits.iter().any(|(r, s)| s.is_empty() && r.contains(&n.range().start))
            {
                edits.push((a.range_value(), new.clone()));
            }
        }
        for n in load_fonts(d) {
            if let Some(a) = attribute(n, "URI")
                && let Some(new) = pieces[i].renamed_fonts.get(a.value())
            {
                edits.push((a.range_value(), new.clone()));
            }
            if let Some(a) = attribute(n, "Id")
                && let Some(new) = font_ids[i].get(a.value())
                && new != a.value()
            {
                edits.push((a.range_value(), new.clone()));
            }
        }
        let list = if smpte {
            child(root, "SubtitleList")
                .ok_or_else(|| Error::Xml("no SubtitleList in the subtitle document".into()))?
        } else {
            root
        };
        if i == 0 {
            let (id_tag, id) = if smpte {
                ("Id", format!("urn:uuid:{}", o.id))
            } else {
                ("SubtitleID", o.id.to_string())
            };
            for (tag, value) in [(id_tag, id), ("ReelNumber", o.reel_number.to_string())] {
                if let Some(text) = child(root, tag).and_then(|n| n.children().find(Node::is_text))
                {
                    edits.push((text.range(), value));
                }
            }
            // After the last LoadFont (or, with none, before the list's first content).
            let fonts_at = load_fonts(d).last().map(|n| n.range().end);
            if let Some(p) = fonts_at {
                edits.push((p..p, FONT_MARK.into()));
            }
            match end_tag(t, list) {
                Some(p) => edits.push((p..p, LIST_MARK.into())),
                // `<SubtitleList/>`
                None => {
                    let q = &t[list.range()];
                    let name = q[1..]
                        .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
                        .next()
                        .unwrap_or("SubtitleList");
                    edits.push((list.range(), format!("<{name}>{LIST_MARK}</{name}>")));
                }
            }
            out = apply(t, 0..t.len(), &edits);
        } else {
            for (n, new) in load_fonts(d).zip(&new_fonts[i]) {
                if *new {
                    extra_fonts.push_str("\n  ");
                    extra_fonts.push_str(&apply(t, n.range(), &edits));
                }
            }
            for n in list
                .children()
                .filter(|n| matches!(n.tag_name().name(), "Font" | "Subtitle"))
            {
                extra_lists.push_str(&apply(t, n.range(), &edits));
                extra_lists.push('\n');
            }
        }
    }
    if total == 0 {
        // The schema needs a Subtitle: one blank one.
        let q = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}:")
        };
        let (fade, v, font_attr) = if smpte {
            ("00:00:00:00", ("Valign", "Vposition"), "ID")
        } else {
            ("0", ("VAlign", "VPosition"), "Id")
        };
        let (start, end) = crate::blank_span(at as f64 / o.fps as f64);
        let time = |t: f64| format_time((t * rate as f64).round() as u64, smpte, rate);
        let font = fonts
            .first()
            .map(|f| format!(" {font_attr}=\"{}\"", f.0))
            .unwrap_or_default();
        extra_lists = format!(
            "<{q}Font{font}><{q}Subtitle SpotNumber=\"1\" TimeIn=\"{}\" TimeOut=\"{}\" \
             FadeUpTime=\"{fade}\" FadeDownTime=\"{fade}\"><{q}Text {}=\"bottom\" {}=\"8\"> \
             </{q}Text></{q}Subtitle></{q}Font>\n",
            time(start),
            time(end),
            v.0,
            v.1
        );
    }
    let xml = out
        .replace(FONT_MARK, &extra_fonts)
        .replace(LIST_MARK, &extra_lists);
    Document::parse(&xml).map_err(|e| Error::Xml(format!("the edited subtitles: {e}")))?;
    Ok(Spliced {
        xml,
        subtitles: total,
        cut,
        dropped,
    })
}

/// The font files an Interop document loads (`LoadFont` URIs) and the images it shows, by file
/// name without extension; for SMPTE, the resource ids of both.
pub fn dcp_xml_resources(xml: &str) -> Result<Vec<String>> {
    let text = xml.trim_start_matches('\u{feff}');
    let doc = Document::parse(text).map_err(|e| Error::Xml(e.to_string()))?;
    let smpte = doc.root_element().tag_name().name() == "SubtitleReel";
    let mut out: Vec<String> = load_fonts(&doc)
        .map(|n| font_source(n, smpte, &HashMap::new()))
        .chain(
            doc.descendants()
                .filter(|n| n.tag_name().name() == "Image")
                .filter_map(|n| n.text())
                .map(|t| t.trim().trim_start_matches("urn:uuid:").to_string()),
        )
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

fn font_source(n: Node, smpte: bool, renamed: &HashMap<String, String>) -> String {
    if smpte {
        n.text()
            .unwrap_or("")
            .trim()
            .trim_start_matches("urn:uuid:")
            .to_string()
    } else {
        let uri = attribute(n, "URI").map_or("", |a| a.value());
        renamed.get(uri).map_or(uri, String::as_str).to_string()
    }
}

fn load_fonts<'a, 'i: 'a>(d: &'a Document<'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    d.root_element()
        .children()
        .filter(|n| n.tag_name().name() == "LoadFont")
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.tag_name().name() == name)
}

/// SMPTE and Interop spell attribute names with different capitals.
fn attribute<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<roxmltree::Attribute<'a, 'i>> {
    n.attributes().find(|a| a.name().eq_ignore_ascii_case(name))
}

/// A subtitle with no image and no visible text.
fn is_blank(n: Node) -> bool {
    !n.descendants().any(|c| {
        c.tag_name().name() == "Image"
            || (c.is_text() && c.text().is_some_and(|t| !t.trim().is_empty()))
    })
}

/// The namespace prefix of an element's tag as written.
fn prefix_of(text: &str, n: Node) -> String {
    let tag = text[n.range()][1..]
        .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .next()
        .unwrap_or("");
    tag.split_once(':').map_or("", |p| p.0).to_string()
}

/// Where `n`'s end tag starts; `None` for `<n/>`.
fn end_tag(text: &str, n: Node) -> Option<usize> {
    let range = n.range();
    let s = &text[range.clone()];
    if s.ends_with("/>") && !n.has_children() {
        return None;
    }
    s.rfind("</").map(|p| range.start + p)
}

/// Sets an attribute, adding it when missing.
fn set(edits: &mut Vec<(Range<usize>, String)>, n: Node, name: &str, value: &str) {
    match attribute(n, name) {
        Some(a) => edits.push((a.range_value(), value.to_string())),
        None => {
            // After the last attribute (a Subtitle always has TimeIn).
            if let Some(p) = n.attributes().map(|a| a.range().end).max() {
                edits.push((p..p, format!(" {name}=\"{value}\"")));
            }
        }
    }
}

/// `text[range]` with the edits that fall inside it. Edits inside a removed range are dropped.
fn apply(text: &str, range: Range<usize>, edits: &[(Range<usize>, String)]) -> String {
    let mut inside: Vec<&(Range<usize>, String)> = edits
        .iter()
        .filter(|(r, _)| r.start >= range.start && r.end <= range.end)
        .collect();
    inside.sort_by_key(|(r, _)| (r.start, std::cmp::Reverse(r.end)));
    let mut out = String::with_capacity(range.len());
    let mut at = range.start;
    for (r, s) in inside {
        if r.start < at {
            continue;
        }
        out.push_str(&text[at..r.start]);
        out.push_str(s);
        at = r.end;
    }
    out.push_str(&text[at..range.end]);
    out
}

/// A time in ticks: SMPTE `HH:MM:SS:EE` at `rate`; Interop `HH:MM:SS:TTT` (4 ms ticks) or
/// `HH:MM:SS.sss`.
fn parse_time(s: &str, smpte: bool, rate: u64) -> Option<u64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    let num = |i: usize| parts.get(i).and_then(|p| p.parse::<u64>().ok());
    let hm = num(0)? * 3600 + num(1)? * 60;
    if parts.len() == 3 {
        let sec: f64 = parts[2].parse().ok()?;
        return (sec >= 0.0).then(|| hm * rate + (sec * rate as f64).round() as u64);
    }
    let _ = smpte;
    Some((hm + num(2)?) * rate + num(3)?)
}

fn format_time(ticks: u64, smpte: bool, rate: u64) -> String {
    let (s, f) = (ticks / rate, ticks % rate);
    let hms = format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    if smpte {
        format!("{hms}:{f:02}")
    } else {
        format!("{hms}:{f:03}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Subtitles;

    fn smpte(font: &str, subs: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?>\n<SubtitleReel xmlns=\"http://www.smpte-ra.org/schemas/428-7/2010/DCST\">\
             <Id>urn:uuid:00000000-0000-0000-0000-000000000000</Id><ReelNumber>7</ReelNumber>\
             <Language>fr</Language><EditRate>24 1</EditRate><TimeCodeRate>24</TimeCodeRate>\
             <LoadFont ID=\"f\">urn:uuid:{font}</LoadFont><SubtitleList><Font ID=\"f\">{subs}</Font></SubtitleList></SubtitleReel>"
        )
    }
    fn sub(a: &str, b: &str, text: &str) -> String {
        format!(
            "<Subtitle SpotNumber=\"9\" TimeIn=\"{a}\" TimeOut=\"{b}\" FadeUpTime=\"00:00:00:02\"><Text Vposition=\"8\">{text}</Text></Subtitle>"
        )
    }
    fn piece(xml: &str, from: u64, len: u64) -> SplicePiece<'_> {
        SplicePiece {
            xml,
            from,
            len,
            renamed_fonts: HashMap::new(),
        }
    }
    fn options() -> SpliceOptions {
        SpliceOptions {
            id: Uuid::from_u128(5),
            reel_number: 1,
            fps: 24,
        }
    }
    fn times(s: &Spliced) -> Vec<(u64, u64, String)> {
        Subtitles::parse_dcp_xml(&s.xml)
            .unwrap()
            .entries
            .iter()
            .map(|e| {
                (
                    (e.start * 24.0).round() as u64,
                    (e.end * 24.0).round() as u64,
                    e.lines[0].text(),
                )
            })
            .collect()
    }

    #[test]
    fn a_window_retimes_cuts_and_drops() {
        let x = smpte(
            "a",
            &[
                sub("00:00:01:00", "00:00:03:00", "early"),
                sub("00:00:03:12", "00:00:05:00", "cut"),
                sub("00:00:06:00", "00:00:08:00", "whole"),
                sub("00:00:09:20", "00:00:12:00", "sliver"),
            ]
            .concat(),
        );
        // Frames 96..240: from 4 s to 10 s.
        let s = splice_dcp_xml(&[piece(&x, 96, 144)], &options()).unwrap();
        assert_eq!(times(&s), [(0, 24, "cut".into()), (48, 96, "whole".into())]);
        assert_eq!((s.subtitles, s.cut, s.dropped), (2, 1, 1));
        assert!(s.xml.contains(&format!("urn:uuid:{}", Uuid::from_u128(5))));
        assert!(s.xml.contains("<ReelNumber>1</ReelNumber>"));
        // The cut one no longer fades in; the other still does.
        assert_eq!(s.xml.matches("FadeUpTime=\"00:00:00:00\"").count(), 1);
        assert_eq!(s.xml.matches("FadeUpTime=\"00:00:00:02\"").count(), 1);
        assert!(s.xml.contains("SpotNumber=\"2\""));
    }

    #[test]
    fn splitting_and_joining_gives_the_original_times() {
        let x = smpte(
            "a",
            &[
                sub("00:00:01:00", "00:00:03:00", "one"),
                sub("00:00:04:00", "00:00:06:00", "across"),
                sub("00:00:07:00", "00:00:08:00", "two"),
            ]
            .concat(),
        );
        let a = splice_dcp_xml(&[piece(&x, 0, 120)], &options()).unwrap();
        let b = splice_dcp_xml(&[piece(&x, 120, 120)], &options()).unwrap();
        assert_eq!(times(&a)[1], (96, 120, "across".into()));
        assert_eq!(times(&b)[0], (0, 24, "across".into()));
        let j =
            splice_dcp_xml(&[piece(&a.xml, 0, 120), piece(&b.xml, 0, 120)], &options()).unwrap();
        assert_eq!(times(&j), {
            let whole = splice_dcp_xml(&[piece(&x, 0, 240)], &options()).unwrap();
            times(&whole)
        });
        assert_eq!(j.xml.matches("<LoadFont").count(), 1);
    }

    #[test]
    fn different_fonts_with_one_id_are_kept_apart() {
        let a = smpte("a", &sub("00:00:01:00", "00:00:03:00", "one"));
        let b = smpte("b", &sub("00:00:01:00", "00:00:03:00", "two"));
        let j = splice_dcp_xml(&[piece(&a, 0, 96), piece(&b, 0, 96)], &options()).unwrap();
        assert!(j.xml.contains("<LoadFont ID=\"f\">urn:uuid:a</LoadFont>"));
        assert!(j.xml.contains("<LoadFont ID=\"f_2\">urn:uuid:b</LoadFont>"));
        assert!(j.xml.contains("<Font ID=\"f_2\">"));
        assert_eq!(times(&j)[1], (120, 168, "two".into()));
        assert_eq!(dcp_xml_resources(&j.xml).unwrap(), ["a", "b"]);
    }

    #[test]
    fn an_empty_window_gets_the_placeholder_once() {
        let x = smpte("a", &sub("00:00:01:00", "00:00:03:00", "one"));
        let e = splice_dcp_xml(&[piece(&x, 96, 48)], &options()).unwrap();
        assert_eq!(e.subtitles, 0);
        assert_eq!(e.xml.matches("<Subtitle ").count(), 1);
        assert!(e.xml.contains("TimeOut=\"00:00:02:00\""));
        // Joined with real subtitles, the placeholder goes away.
        let j = splice_dcp_xml(&[piece(&e.xml, 0, 48), piece(&x, 0, 96)], &options()).unwrap();
        assert_eq!(times(&j), [(72, 120, "one".into())]);
        assert_eq!(j.xml.matches("<Subtitle ").count(), 1);
    }

    #[test]
    fn interop_ticks_and_renamed_fonts() {
        let x = "<DCSubtitle Version=\"1.0\"><SubtitleID>x</SubtitleID><ReelNumber>1</ReelNumber>\
                 <Language>English</Language><LoadFont Id=\"A\" URI=\"font.ttf\"/>\
                 <Font Id=\"A\"><Subtitle SpotNumber=\"1\" TimeIn=\"00:00:01:125\" TimeOut=\"00:00:03.000\">\
                 <Image VPosition=\"8\">pic</Image></Subtitle></Font></DCSubtitle>";
        let mut p = piece(x, 0, 96);
        p.renamed_fonts
            .insert("font.ttf".into(), "font_2.ttf".into());
        let j = splice_dcp_xml(&[piece(x, 24, 72), p], &options()).unwrap();
        assert!(
            j.xml
                .contains("TimeIn=\"00:00:00:125\" TimeOut=\"00:00:02:000\"")
        );
        assert!(
            j.xml
                .contains("TimeIn=\"00:00:04:125\" TimeOut=\"00:00:06:000\"")
        );
        assert!(j.xml.contains("<LoadFont Id=\"A_2\" URI=\"font_2.ttf\"/>"));
        assert_eq!(
            dcp_xml_resources(&j.xml).unwrap(),
            ["font.ttf", "font_2.ttf", "pic"]
        );
    }
}
