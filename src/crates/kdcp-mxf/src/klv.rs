//! KLV encoding: BER lengths, big-endian values, local sets and the primer pack.

use std::collections::BTreeMap;

use kdcp_core::{Timestamp, Uuid};

use crate::ul::{self, Ul};

/// asdcplib always writes 4-byte BER lengths (`0x83 xx xx xx`); we do the same so headers can
/// be patched in place and sizes are predictable.
pub const BER_LEN: usize = 4;

pub fn ber4(len: usize) -> [u8; 4] {
    debug_assert!(len <= 0x00ff_ffff, "length {len} needs a longer BER");
    let b = (len as u32).to_be_bytes();
    [0x83, b[1], b[2], b[3]]
}

/// BER length for any size (longer form only when 4 bytes can't hold it).
pub fn ber(len: usize) -> Vec<u8> {
    if len <= 0x00ff_ffff {
        ber4(len).to_vec()
    } else {
        let mut v = vec![0x88];
        v.extend_from_slice(&(len as u64).to_be_bytes());
        v
    }
}

/// Appends a whole KLV packet.
pub fn put_klv(out: &mut Vec<u8>, key: &Ul, value: &[u8]) {
    out.extend_from_slice(key);
    out.extend_from_slice(&ber(value.len()));
    out.extend_from_slice(value);
}

/// Reads a BER length at `buf[0..]`: returns (length, bytes used).
pub fn read_ber(buf: &[u8]) -> Option<(u64, usize)> {
    let first = *buf.first()?;
    if first < 0x80 {
        return Some((first as u64, 1));
    }
    let n = (first & 0x7f) as usize;
    if n == 0 || n > 8 || buf.len() < 1 + n {
        return None;
    }
    let len = buf[1..=n]
        .iter()
        .fold(0u64, |acc, &b| (acc << 8) | b as u64);
    Some((len, 1 + n))
}

/// Big-endian value builder.
#[derive(Default)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    pub fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    pub fn u16(mut self, v: u16) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn raw(mut self, v: &[u8]) -> Self {
        self.0.extend_from_slice(v);
        self
    }
}

pub fn u8v(v: u8) -> Vec<u8> {
    vec![v]
}
pub fn u16v(v: u16) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}
pub fn u32v(v: u32) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}
pub fn u64v(v: u64) -> Vec<u8> {
    v.to_be_bytes().to_vec()
}
pub fn rational(num: u32, den: u32) -> Vec<u8> {
    Bytes::default().u32(num).u32(den).0
}

/// UTF-16BE without a terminator, as asdcplib writes strings.
pub fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

pub fn decode_utf16(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// MXF timestamp: year (u16), month, day, hour, minute, second, quarter-milliseconds.
pub fn timestamp(t: Timestamp) -> Vec<u8> {
    let (y, mo, d, h, mi, s) = t.to_utc();
    Bytes::default()
        .u16(y as u16)
        .u8(mo as u8)
        .u8(d as u8)
        .u8(h as u8)
        .u8(mi as u8)
        .u8(s as u8)
        .u8(0)
        .0
}

/// A batch (array) header plus items of equal size.
pub fn batch<T: AsRef<[u8]>>(items: &[T], item_size: u32) -> Vec<u8> {
    let mut v = Bytes::default().u32(items.len() as u32).u32(item_size).0;
    for i in items {
        v.extend_from_slice(i.as_ref());
    }
    v
}

/// SMPTE UMID for a package; the material number is the asset UUID's bytes, as asdcplib
/// writes it. (`klvwalk` *displays* the two halves swapped; the bytes are in UUID order.)
pub fn umid(material: Uuid) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..12].copy_from_slice(&[
        0x06, 0x0a, 0x2b, 0x34, 0x01, 0x01, 0x01, 0x05, 0x01, 0x01, 0x0f, 0x20,
    ]);
    out[12] = 0x13;
    out[16..].copy_from_slice(material.as_bytes());
    out
}

/// Inverse of [`umid`].
pub fn umid_material(umid: &[u8]) -> Option<Uuid> {
    Uuid::from_slice(umid.get(16..32)?).ok()
}

/// A header-metadata property: a fixed local tag, or a UL that gets a per-file dynamic tag.
#[derive(Clone, Copy, Debug)]
pub enum Prop {
    Static(u16, Ul),
    Dynamic(Ul),
}

/// Tracks which tags are used and assigns dynamic tags (0xffff downwards, in order of use).
#[derive(Default)]
pub struct Primer {
    used: BTreeMap<u16, Ul>,
    dynamic: Vec<(Ul, u16)>,
}

impl Primer {
    pub fn tag(&mut self, prop: Prop) -> u16 {
        match prop {
            Prop::Static(tag, ul) => {
                self.used.insert(tag, ul);
                tag
            }
            Prop::Dynamic(ul) => {
                if let Some(&(_, t)) = self.dynamic.iter().find(|(u, _)| *u == ul) {
                    return t;
                }
                let t = 0xffff - self.dynamic.len() as u16;
                self.dynamic.push((ul, t));
                self.used.insert(t, ul);
                t
            }
        }
    }

    /// The primer pack KLV, entries sorted by tag.
    pub fn to_klv(&self) -> Vec<u8> {
        let mut v = Bytes::default().u32(self.used.len() as u32).u32(18).0;
        for (tag, ul) in &self.used {
            v.extend_from_slice(&tag.to_be_bytes());
            v.extend_from_slice(ul);
        }
        let mut out = Vec::new();
        put_klv(&mut out, &ul::PRIMER, &v);
        out
    }
}

/// Builds one local set.
pub struct LocalSet {
    key: Ul,
    body: Vec<u8>,
}

impl LocalSet {
    pub fn new(key: Ul, instance: Uuid, primer: &mut Primer) -> Self {
        let mut s = LocalSet {
            key,
            body: Vec::new(),
        };
        s.prop(primer, props::INSTANCE_UID, instance.as_bytes());
        s
    }

    pub fn prop(&mut self, primer: &mut Primer, prop: Prop, value: &[u8]) -> &mut Self {
        let tag = primer.tag(prop);
        self.body.extend_from_slice(&tag.to_be_bytes());
        self.body
            .extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.body.extend_from_slice(value);
        self
    }

    pub fn finish(self, out: &mut Vec<u8>) {
        put_klv(out, &self.key, &self.body);
    }
}

/// Static property tags (SMPTE ST 377-1 Annex) used in DCP track files.
pub mod props {
    use super::Prop::{self, Static};
    use crate::ul::Ul;

    const fn u(hex: u128) -> Ul {
        hex.to_be_bytes()
    }

    pub const INSTANCE_UID: Prop = Static(0x3c0a, u(0x060e2b34_01010101_01011502_00000000));
    // Preface
    pub const LAST_MODIFIED: Prop = Static(0x3b02, u(0x060e2b34_01010102_07020110_02040000));
    pub const VERSION: Prop = Static(0x3b05, u(0x060e2b34_01010102_03010201_05000000));
    pub const OBJECT_MODEL_VERSION: Prop = Static(0x3b07, u(0x060e2b34_01010102_03010201_04000000));
    pub const PRIMARY_PACKAGE: Prop = Static(0x3b08, u(0x060e2b34_01010104_06010104_01080000));
    pub const IDENTIFICATIONS: Prop = Static(0x3b06, u(0x060e2b34_01010102_06010104_06040000));
    pub const CONTENT_STORAGE: Prop = Static(0x3b03, u(0x060e2b34_01010102_06010104_02010000));
    pub const OPERATIONAL_PATTERN: Prop = Static(0x3b09, u(0x060e2b34_01010105_01020203_00000000));
    pub const ESSENCE_CONTAINERS: Prop = Static(0x3b0a, u(0x060e2b34_01010105_01020210_02010000));
    pub const DM_SCHEMES: Prop = Static(0x3b0b, u(0x060e2b34_01010105_01020210_02020000));
    // Identification
    pub const THIS_GENERATION: Prop = Static(0x3c09, u(0x060e2b34_01010102_05200701_01000000));
    pub const COMPANY_NAME: Prop = Static(0x3c01, u(0x060e2b34_01010102_05200701_02010000));
    pub const PRODUCT_NAME: Prop = Static(0x3c02, u(0x060e2b34_01010102_05200701_03010000));
    pub const PRODUCT_VERSION: Prop = Static(0x3c03, u(0x060e2b34_01010102_05200701_04000000));
    pub const VERSION_STRING: Prop = Static(0x3c04, u(0x060e2b34_01010102_05200701_05010000));
    pub const PRODUCT_UID: Prop = Static(0x3c05, u(0x060e2b34_01010102_05200701_07000000));
    pub const MODIFICATION_DATE: Prop = Static(0x3c06, u(0x060e2b34_01010102_07020110_02030000));
    pub const TOOLKIT_VERSION: Prop = Static(0x3c07, u(0x060e2b34_01010102_05200701_0a000000));
    pub const PLATFORM: Prop = Static(0x3c08, u(0x060e2b34_01010102_05200701_06010000));
    // ContentStorage / EssenceContainerData
    pub const PACKAGES: Prop = Static(0x1901, u(0x060e2b34_01010102_06010104_05010000));
    pub const ESSENCE_CONTAINER_DATA: Prop =
        Static(0x1902, u(0x060e2b34_01010102_06010104_05020000));
    pub const LINKED_PACKAGE: Prop = Static(0x2701, u(0x060e2b34_01010102_06010106_01000000));
    pub const INDEX_SID: Prop = Static(0x3f06, u(0x060e2b34_01010104_01030405_00000000));
    pub const BODY_SID: Prop = Static(0x3f07, u(0x060e2b34_01010104_01030404_00000000));
    // Packages and tracks
    pub const PACKAGE_UID: Prop = Static(0x4401, u(0x060e2b34_01010101_01011510_00000000));
    pub const PACKAGE_NAME: Prop = Static(0x4402, u(0x060e2b34_01010101_01030302_01000000));
    pub const TRACKS: Prop = Static(0x4403, u(0x060e2b34_01010102_06010104_06050000));
    pub const PACKAGE_MODIFIED: Prop = Static(0x4404, u(0x060e2b34_01010102_07020110_02050000));
    pub const PACKAGE_CREATED: Prop = Static(0x4405, u(0x060e2b34_01010102_07020110_01030000));
    pub const DESCRIPTOR: Prop = Static(0x4701, u(0x060e2b34_01010102_06010104_02030000));
    pub const TRACK_ID: Prop = Static(0x4801, u(0x060e2b34_01010102_01070101_00000000));
    pub const TRACK_NAME: Prop = Static(0x4802, u(0x060e2b34_01010102_01070102_01000000));
    pub const TRACK_SEQUENCE: Prop = Static(0x4803, u(0x060e2b34_01010102_06010104_02040000));
    pub const TRACK_NUMBER: Prop = Static(0x4804, u(0x060e2b34_01010102_01040103_00000000));
    pub const EDIT_RATE: Prop = Static(0x4b01, u(0x060e2b34_01010102_05300405_00000000));
    pub const ORIGIN: Prop = Static(0x4b02, u(0x060e2b34_01010102_07020103_01030000));
    // Components
    pub const DATA_DEFINITION: Prop = Static(0x0201, u(0x060e2b34_01010102_04070100_00000000));
    pub const DURATION: Prop = Static(0x0202, u(0x060e2b34_01010102_07020201_01030000));
    pub const COMPONENTS: Prop = Static(0x1001, u(0x060e2b34_01010102_06010104_06090000));
    pub const START_POSITION: Prop = Static(0x1201, u(0x060e2b34_01010102_07020103_01040000));
    pub const SOURCE_PACKAGE_ID: Prop = Static(0x1101, u(0x060e2b34_01010102_06010103_01000000));
    pub const SOURCE_TRACK_ID: Prop = Static(0x1102, u(0x060e2b34_01010102_06010103_02000000));
    pub const START_TIMECODE: Prop = Static(0x1501, u(0x060e2b34_01010102_07020103_01050000));
    pub const ROUNDED_TC_BASE: Prop = Static(0x1502, u(0x060e2b34_01010102_04040101_02060000));
    pub const DROP_FRAME: Prop = Static(0x1503, u(0x060e2b34_01010101_04040101_05000000));
    pub const EVENT_COMMENT: Prop = Static(0x0602, u(0x060e2b34_01010102_05300404_01000000));
    pub const DM_FRAMEWORK: Prop = Static(0x6101, u(0x060e2b34_01010105_06010104_020c0000));
    // File descriptors
    pub const LINKED_TRACK_ID: Prop = Static(0x3006, u(0x060e2b34_01010105_06010103_05000000));
    pub const SAMPLE_RATE: Prop = Static(0x3001, u(0x060e2b34_01010101_04060101_00000000));
    pub const CONTAINER_DURATION: Prop = Static(0x3002, u(0x060e2b34_01010101_04060102_00000000));
    pub const ESSENCE_CONTAINER: Prop = Static(0x3004, u(0x060e2b34_01010102_06010104_01020000));
    pub const VIDEO_LINE_MAP: Prop = Static(0x320d, u(0x060e2b34_01010102_04010302_05000000));
    pub const FRAME_LAYOUT: Prop = Static(0x320c, u(0x060e2b34_01010101_04010301_04000000));
    pub const STORED_WIDTH: Prop = Static(0x3203, u(0x060e2b34_01010101_04010502_02000000));
    pub const STORED_HEIGHT: Prop = Static(0x3202, u(0x060e2b34_01010101_04010502_01000000));
    pub const ASPECT_RATIO: Prop = Static(0x320e, u(0x060e2b34_01010101_04010101_01000000));
    pub const PICTURE_CODING: Prop = Static(0x3201, u(0x060e2b34_01010102_04010601_00000000));
    pub const COMPONENT_MAX_REF: Prop = Static(0x3406, u(0x060e2b34_01010105_04010503_0b000000));
    pub const COMPONENT_MIN_REF: Prop = Static(0x3407, u(0x060e2b34_01010105_04010503_0c000000));
    pub const PIXEL_LAYOUT: Prop = Static(0x3401, u(0x060e2b34_01010102_04010503_06000000));
    pub const TRANSFER: Prop = Static(0x3210, u(0x060e2b34_01010102_04010201_01010200));
    pub const COLOUR_PRIMARIES: Prop = Static(0x3219, u(0x060e2b34_01010109_04010201_01060100));
    pub const CODING_EQUATIONS: Prop = Static(0x321a, u(0x060e2b34_01010102_04010201_01030100));
    pub const SCANNING_DIRECTION: Prop = Static(0x3405, u(0x060e2b34_01010105_04010404_01000000));
    pub const COMPONENT_DEPTH: Prop = Static(0x3301, u(0x060e2b34_01010102_04010503_0a000000));
    pub const H_SUBSAMPLING: Prop = Static(0x3302, u(0x060e2b34_01010101_04010501_05000000));
    pub const COLOUR_SITING: Prop = Static(0x3303, u(0x060e2b34_01010101_04010501_06000000));
    pub const BLACK_REF: Prop = Static(0x3304, u(0x060e2b34_01010101_04010503_03000000));
    pub const WHITE_REF: Prop = Static(0x3305, u(0x060e2b34_01010101_04010503_04000000));
    pub const COLOUR_RANGE: Prop = Static(0x3306, u(0x060e2b34_01010102_04010503_05000000));
    pub const V_SUBSAMPLING: Prop = Static(0x3308, u(0x060e2b34_01010102_04010501_10000000));
    pub const AUDIO_SAMPLING_RATE: Prop = Static(0x3d03, u(0x060e2b34_01010105_04020301_01010000));
    pub const LOCKED: Prop = Static(0x3d02, u(0x060e2b34_01010104_04020301_04000000));
    pub const CHANNEL_COUNT: Prop = Static(0x3d07, u(0x060e2b34_01010105_04020101_04000000));
    pub const QUANTIZATION_BITS: Prop = Static(0x3d01, u(0x060e2b34_01010104_04020303_04000000));
    pub const BLOCK_ALIGN: Prop = Static(0x3d0a, u(0x060e2b34_01010105_04020302_01000000));
    pub const AVG_BPS: Prop = Static(0x3d09, u(0x060e2b34_01010105_04020303_05000000));
    pub const CHANNEL_ASSIGNMENT: Prop = Static(0x3d32, u(0x060e2b34_01010107_04020101_05000000));
    pub const DATA_ESSENCE_CODING: Prop = Static(0x3e01, u(0x060e2b34_01010103_04030302_00000000));
    /// The same tag under the name ST 429-18 gives it.
    pub const DATA_ESSENCE_CODING_IA: Prop =
        Static(0x3e01, u(0x060e2b34_01010105_04030302_00000000));
    // Index table segment
    pub const INDEX_EDIT_RATE: Prop = Static(0x3f0b, u(0x060e2b34_01010105_05300406_00000000));
    pub const INDEX_START: Prop = Static(0x3f0c, u(0x060e2b34_01010105_07020103_010a0000));
    pub const INDEX_DURATION: Prop = Static(0x3f0d, u(0x060e2b34_01010105_07020201_01020000));
    pub const EDIT_UNIT_BYTE_COUNT: Prop = Static(0x3f05, u(0x060e2b34_01010104_04060201_00000000));
    pub const SLICE_COUNT: Prop = Static(0x3f08, u(0x060e2b34_01010104_04040401_01000000));
    pub const POS_TABLE_COUNT: Prop = Static(0x3f0e, u(0x060e2b34_01010105_04040401_07000000));
    pub const DELTA_ENTRIES: Prop = Static(0x3f09, u(0x060e2b34_01010105_04040401_06000000));
    pub const INDEX_ENTRIES: Prop = Static(0x3f0a, u(0x060e2b34_01010105_04040402_05000000));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ber_round_trip() {
        assert_eq!(ber4(120), [0x83, 0, 0, 120]);
        assert_eq!(read_ber(&[0x83, 0, 0x05, 0x96]), Some((1430, 4)));
        assert_eq!(read_ber(&[0x10]), Some((16, 1)));
        assert_eq!(read_ber(&ber(0x0100_0000)), Some((0x0100_0000, 9)));
    }

    #[test]
    fn umid_matches_asdcplib() {
        // Raw bytes from `asdcp-wrap -a 11111111-1111-4111-8111-111111111111`.
        let id = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
        let m = umid(id);
        assert_eq!(
            &m[..],
            &hex("060a2b340101010501010f201300000011111111111141118111111111111111")
        );
        assert_eq!(umid_material(&m), Some(id));
    }

    #[test]
    fn strings_and_timestamps() {
        assert_eq!(utf16("Wi"), vec![0, b'W', 0, b'i']);
        assert_eq!(decode_utf16(&utf16("Picture Track")), "Picture Track");
        let t = Timestamp::from_utc(2026, 10, 8, 14, 35, 40);
        assert_eq!(timestamp(t), hex("07ea0a080e232800"));
    }

    #[test]
    fn dynamic_tags_count_down() {
        let mut p = Primer::default();
        assert_eq!(p.tag(Prop::Dynamic([1; 16])), 0xffff);
        assert_eq!(p.tag(Prop::Dynamic([2; 16])), 0xfffe);
        assert_eq!(p.tag(Prop::Dynamic([1; 16])), 0xffff);
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
