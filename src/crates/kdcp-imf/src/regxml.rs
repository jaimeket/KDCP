//! An essence descriptor as XML (SMPTE ST 2001-1), generated from what the track file states.
//!
//! Elements are named by the SMPTE registers: sets in `395/2014/13/1/aaf`, properties in
//! `335/2012`, structured types in `2003/2012`. Only what IMF Application 2E track files use is
//! in the tables; a property KDCP doesn't know is left out.

use std::fmt::Write;

use kdcp_core::Uuid;
use kdcp_mxf::MetadataSet;

const SETS_NS: &str = "http://www.smpte-ra.org/reg/395/2014/13/1/aaf";
const PROPERTIES_NS: &str = "http://www.smpte-ra.org/reg/335/2012";
const TYPES_NS: &str = "http://www.smpte-ra.org/reg/2003/2012";

#[derive(Clone, Copy)]
enum Kind {
    Uuid,
    Label,
    /// Big-endian unsigned integer of any width.
    Number,
    Rational,
    Utf16,
    Ascii,
    Boolean,
    Hex,
    /// An enumeration by value.
    Names(&'static [&'static str]),
    /// Component codes and depths.
    Layout,
    ComponentSizing,
    /// An array of 32-bit numbers.
    Int32s,
}

/// The byte that tells a set's key from the others, and the set's name.
const SETS: &[(u8, &str)] = &[
    (0x28, "CDCIDescriptor"),
    (0x29, "RGBADescriptor"),
    (0x48, "WAVEPCMDescriptor"),
    (0x5a, "JPEG2000SubDescriptor"),
    (0x64, "DCTimedTextDescriptor"),
    (0x6b, "AudioChannelLabelSubDescriptor"),
    (0x6c, "SoundfieldGroupLabelSubDescriptor"),
];

/// The item designator (last eight bytes) of a property's label, its name and type.
const PROPERTIES: &[(u64, &str, Kind)] = &[
    (0x0101_1502_0000_0000, "InstanceID", Kind::Uuid),
    (0x0601_0103_0500_0000, "LinkedTrackID", Kind::Number),
    (0x0406_0101_0000_0000, "SampleRate", Kind::Rational),
    (0x0406_0102_0000_0000, "EssenceLength", Kind::Number),
    (0x0601_0104_0102_0000, "ContainerFormat", Kind::Label),
    // Picture
    (
        0x0401_0301_0400_0000,
        "FrameLayout",
        Kind::Names(&[
            "FullFrame",
            "SeparateFields",
            "OneField",
            "MixedFields",
            "SegmentedFrame",
        ]),
    ),
    (0x0401_0302_0500_0000, "VideoLineMap", Kind::Int32s),
    (0x0401_0502_0200_0000, "StoredWidth", Kind::Number),
    (0x0401_0502_0100_0000, "StoredHeight", Kind::Number),
    (0x0401_0101_0100_0000, "ImageAspectRatio", Kind::Rational),
    (0x0401_0601_0000_0000, "PictureCompression", Kind::Label),
    (0x0401_0201_0101_0200, "TransferCharacteristic", Kind::Label),
    (0x0401_0201_0103_0100, "CodingEquations", Kind::Label),
    (0x0401_0201_0106_0100, "ColorPrimaries", Kind::Label),
    (0x0401_0503_0b00_0000, "ComponentMaxRef", Kind::Number),
    (0x0401_0503_0c00_0000, "ComponentMinRef", Kind::Number),
    (
        0x0401_0404_0100_0000,
        "ScanningDirection",
        Kind::Names(&["ScanningDirection_LeftToRightTopToBottom"]),
    ),
    (0x0401_0503_0600_0000, "PixelLayout", Kind::Layout),
    (0x0401_0503_0a00_0000, "ComponentDepth", Kind::Number),
    (0x0401_0501_0500_0000, "HorizontalSubsampling", Kind::Number),
    (0x0401_0501_1000_0000, "VerticalSubsampling", Kind::Number),
    (
        0x0401_0501_0600_0000,
        "ColorSiting",
        Kind::Names(&["CoSiting"]),
    ),
    (0x0401_0503_0300_0000, "BlackRefLevel", Kind::Number),
    (0x0401_0503_0400_0000, "WhiteRefLevel", Kind::Number),
    (0x0401_0503_0500_0000, "ColorRange", Kind::Number),
    (0x0401_0603_0100_0000, "Rsiz", Kind::Number),
    (0x0401_0603_0200_0000, "Xsiz", Kind::Number),
    (0x0401_0603_0300_0000, "Ysiz", Kind::Number),
    (0x0401_0603_0400_0000, "XOsiz", Kind::Number),
    (0x0401_0603_0500_0000, "YOsiz", Kind::Number),
    (0x0401_0603_0600_0000, "XTsiz", Kind::Number),
    (0x0401_0603_0700_0000, "YTsiz", Kind::Number),
    (0x0401_0603_0800_0000, "XTOsiz", Kind::Number),
    (0x0401_0603_0900_0000, "YTOsiz", Kind::Number),
    (0x0401_0603_0a00_0000, "Csiz", Kind::Number),
    (
        0x0401_0603_0b00_0000,
        "PictureComponentSizing",
        Kind::ComponentSizing,
    ),
    (0x0401_0603_0c00_0000, "CodingStyleDefault", Kind::Hex),
    (0x0401_0603_0d00_0000, "QuantizationDefault", Kind::Hex),
    (0x0401_0603_0e00_0000, "J2CLayout", Kind::Layout),
    // Sound
    (0x0402_0301_0101_0000, "AudioSampleRate", Kind::Rational),
    (0x0402_0301_0400_0000, "Locked", Kind::Boolean),
    (0x0402_0101_0400_0000, "ChannelCount", Kind::Number),
    (0x0402_0303_0400_0000, "QuantizationBits", Kind::Number),
    (0x0402_0302_0100_0000, "BlockAlign", Kind::Number),
    (0x0402_0303_0500_0000, "AverageBytesPerSecond", Kind::Number),
    (0x0402_0101_0500_0000, "ChannelAssignment", Kind::Label),
    (
        0x0402_0101_0600_0000,
        "ReferenceImageEditRate",
        Kind::Rational,
    ),
    (0x0103_0701_0100_0000, "MCALabelDictionaryID", Kind::Label),
    (0x0103_0701_0200_0000, "MCATagSymbol", Kind::Utf16),
    (0x0103_0701_0300_0000, "MCATagName", Kind::Utf16),
    (0x0103_0701_0500_0000, "MCALinkID", Kind::Uuid),
    (0x0103_0701_0600_0000, "SoundfieldGroupLinkID", Kind::Uuid),
    (0x0103_040a_0000_0000, "MCAChannelID", Kind::Number),
    (0x0301_0102_0315_0000, "RFC5646SpokenLanguage", Kind::Ascii),
    (0x0105_1000_0000_0000, "MCATitle", Kind::Utf16),
    (0x0105_1100_0000_0000, "MCATitleVersion", Kind::Utf16),
    (0x0302_0102_2000_0000, "MCAAudioContentKind", Kind::Utf16),
    (0x0302_0102_2100_0000, "MCAAudioElementKind", Kind::Utf16),
    // Timed text
    (0x0403_0302_0000_0000, "DataEssenceCoding", Kind::Label),
    (0x0101_1512_0000_0000, "ResourceID", Kind::Uuid),
    (0x0409_0500_0000_0000, "UCSEncoding", Kind::Utf16),
    (0x0102_0105_0100_0000, "NamespaceURI", Kind::Utf16),
    (0x0301_0102_0216_0000, "RFC5646LanguageTagList", Kind::Utf16),
];

/// The descriptor set (first) and its sub-descriptors, from
/// [`kdcp_mxf::TrackFile::descriptor_sets`]. `None` when the descriptor isn't one IMF uses.
pub fn descriptor_xml(sets: &[MetadataSet]) -> Option<String> {
    let (main, subs) = sets.split_first()?;
    let name = set_name(main)?;
    let mut x = format!(
        "<r0:{name} xmlns:r0=\"{SETS_NS}\" xmlns:r1=\"{PROPERTIES_NS}\" xmlns:r2=\"{TYPES_NS}\">"
    );
    // The instance id comes first, then the sub-descriptors, then the rest.
    let (id, rest): (Vec<_>, Vec<_>) = main
        .props
        .iter()
        .partition(|(ul, _)| item(ul) == PROPERTIES[0].0);
    for (ul, value) in id {
        property(&mut x, ul, value);
    }
    if !subs.is_empty() {
        x += "<r1:SubDescriptors>";
        for sub in subs {
            let Some(name) = set_name(sub) else { continue };
            write!(x, "<r0:{name}>").expect("string");
            for (ul, value) in &sub.props {
                property(&mut x, ul, value);
            }
            write!(x, "</r0:{name}>").expect("string");
        }
        x += "</r1:SubDescriptors>";
    }
    for (ul, value) in rest {
        property(&mut x, ul, value);
    }
    write!(x, "</r0:{name}>").expect("string");
    Some(x)
}

fn set_name(set: &MetadataSet) -> Option<&'static str> {
    SETS.iter()
        .find(|s| set.key[13..] == [1, s.0, 0])
        .map(|s| s.1)
}

/// The part of a label that names the item; the rest is register and version.
fn item(ul: &[u8; 16]) -> u64 {
    u64::from_be_bytes(ul[8..].try_into().expect("8 bytes"))
}

fn property(x: &mut String, ul: &[u8; 16], v: &[u8]) {
    let Some((_, name, kind)) = PROPERTIES.iter().find(|p| p.0 == item(ul)) else {
        return;
    };
    let number = |b: &[u8]| b.iter().fold(0u64, |n, &b| n << 8 | u64::from(b));
    let text = match kind {
        Kind::Uuid => Uuid::from_slice(v).map(|u| format!("urn:uuid:{u}")).ok(),
        Kind::Label => (v.len() == 16).then(|| label(v)),
        Kind::Number => Some(number(v).to_string()),
        Kind::Rational => {
            (v.len() == 8).then(|| format!("{}/{}", number(&v[..4]), number(&v[4..])))
        }
        Kind::Utf16 => Some(escape(&String::from_utf16_lossy(
            &v.as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .take_while(|&c| c != 0)
                .collect::<Vec<_>>(),
        ))),
        Kind::Ascii => Some(escape(String::from_utf8_lossy(v).trim_end_matches('\0'))),
        Kind::Boolean => Some(if number(v) == 0 { "False" } else { "True" }.into()),
        Kind::Hex => Some(v.iter().fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").expect("string");
            s
        })),
        Kind::Names(names) => names.get(number(v) as usize).map(|s| (*s).to_string()),
        Kind::Layout => Some(layout(v)),
        Kind::Int32s => Some(
            v.get(8..)
                .unwrap_or_default()
                .as_chunks::<4>()
                .0
                .iter()
                .fold(String::new(), |mut s, n| {
                    write!(s, "<r2:Int32>{}</r2:Int32>", i32::from_be_bytes(*n)).expect("string");
                    s
                }),
        ),
        Kind::ComponentSizing => Some(
            v.get(8..)
                .unwrap_or_default()
                .as_chunks::<3>()
                .0
                .iter()
                .fold(String::new(), |mut s, c| {
                    write!(
                        s,
                        "<r2:J2KComponentSizing><r2:Ssiz>{}</r2:Ssiz><r2:XRSiz>{}</r2:XRSiz>\
                     <r2:YRSiz>{}</r2:YRSiz></r2:J2KComponentSizing>",
                        c[0], c[1], c[2]
                    )
                    .expect("string");
                    s
                }),
        ),
    };
    if let Some(t) = text {
        write!(x, "<r1:{name}>{t}</r1:{name}>").expect("string");
    }
}

/// `urn:smpte:ul:060e2b34.0401010d.…`
fn label(v: &[u8]) -> String {
    let mut s = String::from("urn:smpte:ul:");
    for (i, b) in v.iter().enumerate() {
        if i > 0 && i % 4 == 0 {
            s.push('.');
        }
        write!(s, "{b:02x}").expect("string");
    }
    s
}

fn layout(v: &[u8]) -> String {
    v.as_chunks::<2>()
        .0
        .iter()
        .fold(String::new(), |mut s, [code, depth]| {
            let name = match code {
                b'R' => "CompRed",
                b'G' => "CompGreen",
                b'B' => "CompBlue",
                b'Y' => "CompLuma",
                b'U' => "CompColorDifferenceU",
                b'V' => "CompColorDifferenceV",
                _ => "CompNull",
            };
            write!(
                s,
                "<r2:RGBAComponent><r2:Code>{name}</r2:Code>\
                 <r2:ComponentSize>{depth}</r2:ComponentSize></r2:RGBAComponent>"
            )
            .expect("string");
            s
        })
}

pub(crate) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
