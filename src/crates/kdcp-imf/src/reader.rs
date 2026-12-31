//! Reads an IMF package: the asset map, packing lists and compositions.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kdcp_core::{Timestamp, Uuid};
use roxmltree::{Document, Node};

use crate::cpl::{Cpl, EssenceDescriptor, Marker, Resource, Segment, Sequence, SequenceKind};
use crate::regxml::{descriptor_xml, escape};
use crate::{Error, Result};

/// An IMF package on disk.
#[derive(Clone, Debug)]
pub struct Imp {
    pub dir: PathBuf,
    pub cpls: Vec<Cpl>,
    /// Output profile lists: (id, the composition it is for).
    pub opls: Vec<(Uuid, Uuid)>,
    /// Every asset in the asset map, and where it is.
    pub files: HashMap<Uuid, PathBuf>,
    /// What the packing lists say: (base64 hash, size).
    pub packed: HashMap<Uuid, (String, u64)>,
}

/// Whether a folder with an asset map holds an IMF package rather than a DCP.
pub fn is_imf(dir: &Path) -> bool {
    Imp::open(dir).is_ok_and(|p| !p.cpls.is_empty())
}

impl Imp {
    pub fn open(dir: &Path) -> Result<Imp> {
        let map_path = ["ASSETMAP.xml", "ASSETMAP"]
            .iter()
            .map(|n| dir.join(n))
            .find(|p| p.is_file())
            .ok_or_else(|| Error::Invalid(format!("{}: no ASSETMAP", dir.display())))?;
        let mut files = HashMap::new();
        let mut pkls = Vec::new();
        let text = read(&map_path)?;
        let doc = parse(&map_path, &text)?;
        for a in elements(doc.root_element(), "Asset") {
            let (Some(id), Some(path)) = (
                uuid(a, "Id"),
                elements(a, "Path").next().and_then(|p| p.text()),
            ) else {
                continue;
            };
            let relative = path.trim().trim_start_matches("file:///");
            // An asset map only names files inside its own folder.
            if Path::new(relative).components().any(|c| {
                !matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            }) {
                return Err(Error::Invalid(format!(
                    "{}: {path} is outside the package",
                    map_path.display()
                )));
            }
            let file = dir.join(relative);
            if child(a, "PackingList").is_some_and(|p| text_of(p) == "true") {
                pkls.push(file.clone());
            }
            files.insert(id, file);
        }

        let mut packed = HashMap::new();
        let mut compositions = Vec::new();
        for path in &pkls {
            let text = read(path)?;
            let doc = parse(path, &text)?;
            for a in elements(doc.root_element(), "Asset") {
                let Some(id) = uuid(a, "Id") else { continue };
                let value = |n| child(a, n).map(text_of).unwrap_or_default();
                packed.insert(
                    id,
                    (value("Hash").into(), value("Size").parse().unwrap_or(0)),
                );
                if value("Type").starts_with("text/xml") {
                    compositions.push(id);
                }
            }
        }

        let (mut cpls, mut opls) = (Vec::new(), Vec::new());
        for id in compositions {
            let Some(path) = files.get(&id).filter(|p| p.is_file()) else {
                continue;
            };
            let text = read(path)?;
            let doc = parse(path, &text)?;
            let root = doc.root_element();
            let ns = root.tag_name().namespace().unwrap_or_default();
            match root.tag_name().name() {
                "CompositionPlaylist" if ns.contains("/2067-3/") => cpls.push(
                    read_cpl(root)
                        .ok_or_else(|| Error::Xml(path.clone(), "incomplete CPL".into()))?,
                ),
                "OutputProfileList" => {
                    opls.extend(uuid(root, "Id").zip(uuid(root, "CompositionPlaylistId")))
                }
                _ => {}
            }
        }
        Ok(Imp {
            dir: dir.to_path_buf(),
            cpls,
            opls,
            files,
            packed,
        })
    }

    /// Looks for problems. Track files that this package doesn't hold are looked up in `others`
    /// (the original of a supplemental package). `hashes` also reads every file through.
    pub fn check(&self, others: &[Imp], hashes: bool) -> Vec<String> {
        let mut out = Vec::new();
        for (id, (hash, size)) in &self.packed {
            let Some(path) = self.files.get(id) else {
                out.push(format!(
                    "asset {id} is in the packing list but not the asset map"
                ));
                continue;
            };
            let name = path.display();
            match std::fs::metadata(path) {
                Err(e) => out.push(format!("{name}: {e}")),
                Ok(m) if m.len() != *size => out.push(format!(
                    "{name}: {} bytes, the packing list says {size}",
                    m.len()
                )),
                Ok(_) if hashes => match kdcp_dcp::hash_file(path, |_| {}) {
                    Ok(h) if h == *hash => {}
                    Ok(_) => out.push(format!("{name}: its hash differs from the packing list's")),
                    Err(e) => out.push(format!("{name}: {e}")),
                },
                Ok(_) => {}
            }
        }
        if self.cpls.is_empty() {
            out.push("no composition playlist".into());
        }
        for cpl in &self.cpls {
            self.check_cpl(cpl, others, &mut out);
        }
        out
    }

    fn check_cpl(&self, cpl: &Cpl, others: &[Imp], out: &mut Vec<String>) {
        let mut opened: HashMap<Uuid, Option<(u64, Option<String>)>> = HashMap::new();
        for (i, s) in cpl.segments.iter().enumerate() {
            let segment = i + 1;
            let images = s
                .sequences
                .iter()
                .filter(|q| q.kind == SequenceKind::MainImage)
                .count();
            if images != 1 {
                out.push(format!(
                    "CPL {} segment {segment}: {images} main image sequences, not one",
                    cpl.id
                ));
            }
            let lengths: Vec<Option<u64>> = s
                .sequences
                .iter()
                .map(|q| q.frames(cpl.edit_rate))
                .collect();
            if lengths.iter().any(|l| l.is_none() || *l != lengths[0]) {
                out.push(format!(
                    "CPL {} segment {segment}: its sequences last {lengths:?} frames, not the same",
                    cpl.id
                ));
            }
            for r in s.sequences.iter().flat_map(|q| &q.resources) {
                let id = r.track_file_id;
                if r.entry_point + r.source_duration > r.intrinsic_duration {
                    out.push(format!("resource {} goes past the end of {id}", r.id));
                }
                let encoding = cpl.descriptors.iter().find(|d| d.id == r.source_encoding);
                if encoding.is_none() {
                    out.push(format!("resource {}: no essence descriptor", r.id));
                }
                let track = opened.entry(id).or_insert_with(|| {
                    let path = std::iter::once(self)
                        .chain(others)
                        .find_map(|p| p.files.get(&id));
                    let Some(path) = path else {
                        out.push(format!(
                            "track file {id} is not in the package (if it is a supplemental one, \
                             check it together with its original)"
                        ));
                        return None;
                    };
                    match kdcp_mxf::TrackFile::open(path) {
                        Ok(t) if t.asset_id() == id => {
                            Some((t.duration(), descriptor_xml(t.descriptor_sets())))
                        }
                        Ok(t) => {
                            out.push(format!(
                                "{}: its id is {}, not {id}",
                                path.display(),
                                t.asset_id()
                            ));
                            None
                        }
                        Err(e) => {
                            out.push(format!("{}: {e}", path.display()));
                            None
                        }
                    }
                });
                let Some((duration, descriptor)) = track else {
                    continue;
                };
                if *duration != r.intrinsic_duration {
                    out.push(format!(
                        "track file {id} has {duration} edit units, the CPL says {}",
                        r.intrinsic_duration
                    ));
                }
                if let (Some(e), Some(d)) = (encoding, descriptor)
                    && facts(&e.xml) != facts(d)
                {
                    out.push(format!(
                        "track file {id}: its essence descriptor differs from the CPL's"
                    ));
                }
            }
        }
    }
}

/// A descriptor's elements and values, whatever its prefixes and order.
fn facts(xml: &str) -> Vec<(String, String)> {
    let Ok(doc) = Document::parse(xml) else {
        return Vec::new();
    };
    let mut v: Vec<(String, String)> = doc
        .root_element()
        .descendants()
        .filter(|n| n.is_element())
        .map(|n| (n.tag_name().name().to_string(), text_of(n).to_string()))
        .collect();
    v.sort();
    v
}

fn read_cpl(root: Node) -> Option<Cpl> {
    let text = |n| child(root, n).map(|c| text_of(c).to_string());
    let edit_rate = rational(child(root, "EditRate")?)?;
    let descriptors = elements(root, "EssenceDescriptor")
        .filter_map(|d| {
            Some(EssenceDescriptor {
                id: uuid(d, "Id")?,
                xml: d
                    .children()
                    .filter(|c| c.is_element())
                    .nth(1)
                    .map(standalone)?,
            })
        })
        .collect();
    let segments = elements(root, "Segment")
        .filter_map(|s| {
            let list = child(s, "SequenceList")?;
            let markers = child(list, "MarkerSequence")
                .into_iter()
                .flat_map(|m| elements(m, "Marker"))
                .filter_map(|m| {
                    Some(Marker {
                        label: text_of(child(m, "Label")?).into(),
                        offset: text_of(child(m, "Offset")?).parse().ok()?,
                    })
                })
                .collect();
            let sequences = list
                .children()
                .filter(|q| q.is_element() && q.tag_name().name() != "MarkerSequence")
                .filter_map(|q| {
                    Some(Sequence {
                        kind: SequenceKind::from_element(q.tag_name().name()),
                        id: uuid(q, "Id")?,
                        track_id: uuid(q, "TrackId")?,
                        resources: elements(q, "Resource")
                            .map(|r| resource(r, edit_rate))
                            .collect::<Option<_>>()?,
                    })
                })
                .collect();
            Some(Segment {
                id: uuid(s, "Id")?,
                markers,
                sequences,
            })
        })
        .collect();
    let version = elements(root, "ContentVersion").next();
    let version_text = |n| {
        version
            .and_then(|v| child(v, n))
            .map(|c| text_of(c).to_string())
            .unwrap_or_default()
    };
    Some(Cpl {
        id: uuid(root, "Id")?,
        title: text("ContentTitle").unwrap_or_default(),
        annotation: text("Annotation"),
        issue_date: text("IssueDate")
            .and_then(|t| Timestamp::parse_iso8601(&t))
            .unwrap_or_else(Timestamp::now),
        issuer: text("Issuer").unwrap_or_default(),
        creator: text("Creator").unwrap_or_default(),
        content_kind: text("ContentKind").unwrap_or_default(),
        version: (version_text("Id"), version_text("LabelText")),
        edit_rate,
        descriptors,
        applications: elements(root, "ApplicationIdentification")
            .flat_map(|a| {
                text_of(a)
                    .split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect(),
        segments,
    })
}

fn resource(r: Node, composition_rate: (u32, u32)) -> Option<Resource> {
    let number = |n| child(r, n).and_then(|c| text_of(c).parse::<u64>().ok());
    let intrinsic_duration = number("IntrinsicDuration")?;
    let entry_point = number("EntryPoint").unwrap_or(0);
    Some(Resource {
        id: uuid(r, "Id")?,
        edit_rate: match child(r, "EditRate") {
            Some(e) => rational(e)?,
            None => composition_rate,
        },
        intrinsic_duration,
        entry_point,
        source_duration: number("SourceDuration")
            .unwrap_or(intrinsic_duration.checked_sub(entry_point)?),
        repeat: number("RepeatCount").unwrap_or(1),
        source_encoding: uuid(r, "SourceEncoding")?,
        track_file_id: uuid(r, "TrackFileId")?,
        hash: child(r, "Hash").map(|h| text_of(h).to_string()),
    })
}

/// An element as XML that stands by itself: namespaces that ancestors declared come along.
fn standalone(node: Node) -> String {
    fn write(node: Node, namespaces: &mut Vec<String>, out: &mut String) {
        let mut prefix = |ns: Option<&str>| match ns {
            None => String::new(),
            Some(ns) => {
                let i = namespaces.iter().position(|n| n == ns).unwrap_or_else(|| {
                    namespaces.push(ns.to_string());
                    namespaces.len() - 1
                });
                format!("r{i}:")
            }
        };
        let name = format!(
            "{}{}",
            prefix(node.tag_name().namespace()),
            node.tag_name().name()
        );
        out.push('<');
        out.push_str(&name);
        for a in node.attributes() {
            let p = match a.namespace() {
                Some("http://www.w3.org/XML/1998/namespace") => "xml:".into(),
                ns => prefix(ns),
            };
            out.push_str(&format!(" {p}{}=\"{}\"", a.name(), escape(a.value())));
        }
        out.push('>');
        let has_elements = node.children().any(|c| c.is_element());
        for c in node.children() {
            if c.is_element() {
                write(c, namespaces, out);
            } else if c.is_text() && !has_elements {
                out.push_str(&escape(c.text().unwrap_or_default().trim()));
            }
        }
        out.push_str(&format!("</{name}>"));
    }
    let (mut namespaces, mut out) = (Vec::new(), String::new());
    write(node, &mut namespaces, &mut out);
    let declarations: String = namespaces
        .iter()
        .enumerate()
        .map(|(i, ns)| format!(" xmlns:r{i}=\"{}\"", escape(ns)))
        .collect();
    let at = out.find(['>', ' ']).unwrap_or(out.len());
    out.insert_str(at, &declarations);
    out
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| Error::Io(path.into(), e))
}

fn parse<'a>(path: &Path, text: &'a str) -> Result<Document<'a>> {
    Document::parse(text).map_err(|e| Error::Xml(path.into(), e.to_string()))
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|c| c.tag_name().name() == name)
}

fn elements<'a, 'i: 'a>(node: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.descendants()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn text_of<'a>(node: Node<'a, '_>) -> &'a str {
    node.text().unwrap_or_default().trim()
}

fn uuid(node: Node, name: &str) -> Option<Uuid> {
    Uuid::parse_str(text_of(child(node, name)?).trim_start_matches("urn:uuid:")).ok()
}

fn rational(node: Node) -> Option<(u32, u32)> {
    let mut parts = text_of(node).split_whitespace().map(str::parse::<u32>);
    match (
        parts.next()?.ok()?,
        parts.next().map_or(Some(1), Result::ok)?,
    ) {
        (0, _) | (_, 0) => None,
        r => Some(r),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_keep_their_namespaces_when_copied() {
        let doc = Document::parse(
            "<c xmlns=\"urn:cpl\" xmlns:a=\"urn:sets\" xmlns:b=\"urn:props\">\
             <a:D>\n <b:X>1 &amp; 2</b:X>\n <b:Y><a:S/></b:Y>\n</a:D></c>",
        )
        .unwrap();
        let d = doc.root_element().first_element_child().unwrap();
        let xml = standalone(d);
        assert_eq!(
            xml,
            "<r0:D xmlns:r0=\"urn:sets\" xmlns:r1=\"urn:props\"><r1:X>1 &amp; 2</r1:X>\
             <r1:Y><r0:S></r0:S></r1:Y></r0:D>"
        );
        assert_eq!(
            standalone(Document::parse(&xml).unwrap().root_element()),
            xml
        );
    }
}
