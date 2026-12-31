//! The composition playlist (SMPTE ST 2067-3:2016, core constraints ST 2067-2:2016).

use kdcp_core::{Timestamp, Uuid};
use kdcp_dcp::xml::{XmlWriter, urn};

pub(crate) const CPL_NS: &str = "http://www.smpte-ra.org/schemas/2067-3/2016";
pub(crate) const CORE_NS: &str = "http://www.smpte-ra.org/schemas/2067-2/2016";
const XSI_NS: &str = "http://www.w3.org/2001/XMLSchema-instance";
pub(crate) const SHA1: &str = "http://www.w3.org/2000/09/xmldsig#sha1";
const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";

#[derive(Clone, Debug, PartialEq)]
pub struct Cpl {
    pub id: Uuid,
    pub title: String,
    pub annotation: Option<String>,
    pub issue_date: Timestamp,
    pub issuer: String,
    pub creator: String,
    /// `feature`, `trailer`, `episode`…
    pub content_kind: String,
    /// The version's id and what to call it.
    pub version: (String, String),
    pub edit_rate: (u32, u32),
    pub descriptors: Vec<EssenceDescriptor>,
    /// Application identifications (URIs).
    pub applications: Vec<String>,
    pub segments: Vec<Segment>,
}

/// An essence descriptor that resources refer to.
#[derive(Clone, Debug, PartialEq)]
pub struct EssenceDescriptor {
    pub id: Uuid,
    /// The descriptor element, with its own namespace declarations.
    pub xml: String,
}

impl EssenceDescriptor {
    /// What it says in a few words: `1920×1080, 4:2:2 10-bit, BT.709, JPEG 2000 lossy`,
    /// `Standard Stereo, 2 channels, 48000 Hz, en`, `text, fr`.
    pub fn summary(&self) -> String {
        let Ok(doc) = roxmltree::Document::parse(&self.xml) else {
            return "unreadable descriptor".into();
        };
        let root = doc.root_element();
        let get = |name: &str| {
            root.descendants()
                .find(|n| n.tag_name().name() == name)
                .and_then(|n| n.text())
                .map(str::trim)
        };
        let rate = |v: &str| v.trim_end_matches("/1").to_string();
        let mut parts: Vec<String> = Vec::new();
        match root.tag_name().name() {
            kind @ ("CDCIDescriptor" | "RGBADescriptor") => {
                if let (Some(w), Some(h)) = (get("StoredWidth"), get("StoredHeight")) {
                    parts.push(format!("{w}×{h}"));
                }
                parts.push(if kind == "CDCIDescriptor" {
                    let half = get("HorizontalSubsampling") == Some("2");
                    format!(
                        "{} {}-bit",
                        if half { "4:2:2" } else { "Y'CbCr 4:4:4" },
                        get("ComponentDepth").unwrap_or("?")
                    )
                } else {
                    let bits = get("ComponentMaxRef")
                        .and_then(|m| m.parse::<u32>().ok())
                        .map_or(0, |m| m.ilog2() + 1);
                    format!("RGB 4:4:4 {bits}-bit")
                });
                // The item byte of the transfer characteristic's label.
                let item = get("TransferCharacteristic").and_then(|t| t.rsplit('.').next());
                parts.push(
                    match item {
                        Some("01020000") => "BT.709",
                        Some("01090000") => "BT.2020",
                        Some("010a0000") => "PQ",
                        Some("010b0000") => "HLG",
                        _ => "other colour",
                    }
                    .into(),
                );
                // IMF's reversible profiles are 03 01 05 to 07, the lossy ones 02 to 04.
                parts.push(
                    match get("PictureCompression")
                        .and_then(|t| t.rsplit('.').next())
                        .and_then(|t| t.get(4..6))
                    {
                        Some("05" | "06" | "07") => "JPEG 2000 lossless",
                        Some("02" | "03" | "04") => "JPEG 2000 lossy",
                        _ => "other coding",
                    }
                    .into(),
                );
            }
            "WAVEPCMDescriptor" => {
                let field = root
                    .descendants()
                    .find(|n| n.tag_name().name() == "SoundfieldGroupLabelSubDescriptor");
                let of = |name: &str| {
                    field?
                        .children()
                        .find(|n| n.tag_name().name() == name)?
                        .text()
                };
                parts.push(of("MCATagName").unwrap_or("unlabelled").into());
                parts.push(format!("{} channel(s)", get("ChannelCount").unwrap_or("?")));
                parts.extend(get("AudioSampleRate").map(|r| format!("{} Hz", rate(r))));
                parts.extend(of("RFC5646SpokenLanguage").map(String::from));
            }
            "DCTimedTextDescriptor" => {
                parts.push("text".into());
                parts.extend(get("RFC5646LanguageTagList").map(String::from));
            }
            other => parts.push(other.into()),
        }
        parts.join(", ")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub id: Uuid,
    pub markers: Vec<Marker>,
    pub sequences: Vec<Sequence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    /// A ST 2067-3 label, e.g. `FFOC`.
    pub label: String,
    /// Frames from the start of the segment.
    pub offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SequenceKind {
    MainImage,
    MainAudio,
    Subtitles,
    /// Any other sequence, by its element name.
    Other(String),
}

impl SequenceKind {
    pub fn element(&self) -> &str {
        match self {
            SequenceKind::MainImage => "MainImageSequence",
            SequenceKind::MainAudio => "MainAudioSequence",
            SequenceKind::Subtitles => "SubtitlesSequence",
            SequenceKind::Other(name) => name,
        }
    }

    pub(crate) fn from_element(name: &str) -> Self {
        match name {
            "MainImageSequence" => SequenceKind::MainImage,
            "MainAudioSequence" => SequenceKind::MainAudio,
            "SubtitlesSequence" => SequenceKind::Subtitles,
            other => SequenceKind::Other(other.to_string()),
        }
    }
}

/// One segment's part of a virtual track.
#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    pub kind: SequenceKind,
    pub id: Uuid,
    /// The virtual track: the same in every segment.
    pub track_id: Uuid,
    pub resources: Vec<Resource>,
}

/// A stretch of a track file. Durations count in `edit_rate` (samples for sound).
#[derive(Clone, Debug, PartialEq)]
pub struct Resource {
    pub id: Uuid,
    pub edit_rate: (u32, u32),
    pub intrinsic_duration: u64,
    pub entry_point: u64,
    pub source_duration: u64,
    pub repeat: u64,
    /// Id of the [`EssenceDescriptor`].
    pub source_encoding: Uuid,
    pub track_file_id: Uuid,
    /// Base64 SHA-1 of the track file.
    pub hash: Option<String>,
}

impl Resource {
    /// The whole of a track file.
    pub fn whole(track_file: Uuid, encoding: Uuid, edit_rate: (u32, u32), duration: u64) -> Self {
        Resource {
            id: Uuid::new_v4(),
            edit_rate,
            intrinsic_duration: duration,
            entry_point: 0,
            source_duration: duration,
            repeat: 1,
            source_encoding: encoding,
            track_file_id: track_file,
            hash: None,
        }
    }
}

impl Sequence {
    /// Length in frames at `rate`, when it is a whole number of them.
    pub fn frames(&self, rate: (u32, u32)) -> Option<u64> {
        // Over a common denominator, so mixed edit rates add up exactly.
        let mut total = (0u128, 1u128);
        for r in &self.resources {
            let n = u128::from(r.source_duration * r.repeat)
                * u128::from(r.edit_rate.1)
                * u128::from(rate.0);
            let d = u128::from(r.edit_rate.0) * u128::from(rate.1);
            total = (total.0 * d + n * total.1, total.1 * d);
            let g = gcd(total.0, total.1);
            total = (total.0 / g, total.1 / g);
        }
        (total.1 == 1).then_some(total.0 as u64)
    }
}

fn gcd(a: u128, b: u128) -> u128 {
    if b == 0 { a.max(1) } else { gcd(b, a % b) }
}

impl Cpl {
    /// Length in frames.
    pub fn duration(&self) -> u64 {
        self.segments
            .iter()
            .map(|s| {
                s.sequences
                    .iter()
                    .find(|q| q.kind == SequenceKind::MainImage)
                    .or(s.sequences.first())
                    .and_then(|q| q.frames(self.edit_rate))
                    .unwrap_or(0)
            })
            .sum()
    }

    pub fn to_xml(&self) -> String {
        let rate = |r: (u32, u32)| format!("{} {}", r.0, r.1);
        let mut w = XmlWriter::new();
        w.open(
            "CompositionPlaylist",
            &[
                ("xmlns", CPL_NS),
                ("xmlns:cc", CORE_NS),
                ("xmlns:ds", DSIG_NS),
                ("xmlns:xsi", XSI_NS),
            ],
        )
        .leaf("Id", &urn(self.id))
        .opt_leaf("Annotation", self.annotation.as_deref())
        .leaf("IssueDate", &self.issue_date.to_string())
        .leaf("Issuer", &self.issuer)
        .leaf("Creator", &self.creator)
        .leaf("ContentTitle", &self.title)
        .leaf("ContentKind", &self.content_kind)
        .open("ContentVersionList", &[])
        .open("ContentVersion", &[])
        .leaf("Id", &self.version.0)
        .leaf("LabelText", &self.version.1)
        .close("ContentVersion")
        .close("ContentVersionList")
        .open("EssenceDescriptorList", &[]);
        for d in &self.descriptors {
            w.open("EssenceDescriptor", &[])
                .leaf("Id", &urn(d.id))
                .raw(&d.xml)
                .close("EssenceDescriptor");
        }
        let seconds = self.duration() * u64::from(self.edit_rate.1) / u64::from(self.edit_rate.0);
        w.close("EssenceDescriptorList")
            .leaf("EditRate", &rate(self.edit_rate))
            .leaf(
                "TotalRunningTime",
                &format!(
                    "{:02}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                ),
            )
            .open("ExtensionProperties", &[])
            .leaf("cc:ApplicationIdentification", &self.applications.join(" "))
            .close("ExtensionProperties")
            .open("SegmentList", &[]);
        for s in &self.segments {
            w.open("Segment", &[])
                .leaf("Id", &urn(s.id))
                .open("SequenceList", &[]);
            if !s.markers.is_empty() {
                let length = s
                    .sequences
                    .iter()
                    .find_map(|q| q.frames(self.edit_rate))
                    .unwrap_or(0);
                w.open("MarkerSequence", &[])
                    .leaf("Id", &urn(Uuid::new_v4()))
                    .leaf("TrackId", &urn(self.marker_track()))
                    .open("ResourceList", &[])
                    .open("Resource", &[("xsi:type", "MarkerResourceType")])
                    .leaf("Id", &urn(Uuid::new_v4()))
                    .leaf("EditRate", &rate(self.edit_rate))
                    .leaf("IntrinsicDuration", &length.to_string());
                for m in &s.markers {
                    w.open("Marker", &[])
                        .leaf("Label", &m.label)
                        .leaf("Offset", &m.offset.to_string())
                        .close("Marker");
                }
                w.close("Resource")
                    .close("ResourceList")
                    .close("MarkerSequence");
            }
            for q in &s.sequences {
                let tag = format!("cc:{}", q.kind.element());
                w.open(&tag, &[])
                    .leaf("Id", &urn(q.id))
                    .leaf("TrackId", &urn(q.track_id))
                    .open("ResourceList", &[]);
                for r in &q.resources {
                    w.open("Resource", &[("xsi:type", "TrackFileResourceType")])
                        .leaf("Id", &urn(r.id))
                        .leaf("EditRate", &rate(r.edit_rate))
                        .leaf("IntrinsicDuration", &r.intrinsic_duration.to_string())
                        .leaf("EntryPoint", &r.entry_point.to_string())
                        .leaf("SourceDuration", &r.source_duration.to_string())
                        .leaf("RepeatCount", &r.repeat.to_string())
                        .leaf("SourceEncoding", &urn(r.source_encoding))
                        .leaf("TrackFileId", &urn(r.track_file_id));
                    if let Some(h) = &r.hash {
                        w.leaf("Hash", h)
                            .leaf_attrs("HashAlgorithm", &[("Algorithm", SHA1)], "");
                    }
                    w.close("Resource");
                }
                w.close("ResourceList").close(&tag);
            }
            w.close("SequenceList").close("Segment");
        }
        w.close("SegmentList").close("CompositionPlaylist");
        w.finish()
    }

    /// The marker track's id: one for the whole composition, so it is derived from the CPL's.
    fn marker_track(&self) -> Uuid {
        let mut b = *self.id.as_bytes();
        b[0] ^= 0xff;
        Uuid::from_bytes(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences_add_up_across_edit_rates() {
        let sound = |samples| Resource::whole(Uuid::nil(), Uuid::nil(), (48_000, 1), samples);
        let mut q = Sequence {
            kind: SequenceKind::MainAudio,
            id: Uuid::nil(),
            track_id: Uuid::nil(),
            resources: vec![sound(2002 * 10)],
        };
        assert_eq!(q.frames((24_000, 1001)), Some(10));
        // 29.97 fps has 1601.6 samples in a frame: only every fifth ends on one.
        q.resources = vec![sound(1602), sound(6406)];
        assert_eq!(q.frames((30_000, 1001)), Some(5));
        q.resources.pop();
        assert_eq!(q.frames((30_000, 1001)), None);
    }
}
