//! Track-file reader: descriptor, duration, asset/key IDs, and random access to frames
//! (decrypting and checking the MIC when a key is supplied).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use kdcp_core::Uuid;

use crate::crypto;
use crate::klv::{self, decode_utf16, read_ber};
use crate::mca::{McaLabel, McaLabels};
use crate::ul::{self, Ul, dynamic};
use crate::{Error, Result};

/// What the essence descriptor says about the content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Descriptor {
    Picture {
        width: u32,
        height: u32,
        rsiz: u16,
    },
    Sound {
        sample_rate: u32,
        channels: u32,
        bits: u32,
    },
    /// ST 429-5 timed text: the XML document's Id, its namespace and language, and its
    /// ancillary resources (fonts) as (id, MIME type).
    TimedText {
        resource_id: Uuid,
        namespace: String,
        language: String,
        resources: Vec<(Uuid, String)>,
    },
    /// Immersive audio (ST 429-18).
    Immersive {
        version: Option<u8>,
        max_channels: Option<u16>,
        max_objects: Option<u16>,
        id: Option<Uuid>,
        /// The edit unit that plays with the first picture.
        first_frame: u32,
        sample_rate: Option<u32>,
    },
    /// Other auxiliary data (ST 429-14), known only by its coding label.
    AuxData {
        coding: Ul,
    },
}

#[derive(Clone, Debug)]
enum Index {
    /// Constant bytes per edit unit (sound).
    Constant(u64),
    /// Offset of each edit unit (pictures).
    Variable(Vec<u64>),
}

/// A set of header metadata: its key, and its properties by UL in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataSet {
    pub key: Ul,
    pub props: Vec<(Ul, Vec<u8>)>,
}

type Set = MetadataSet;

impl MetadataSet {
    pub fn get(&self, ul: &Ul) -> Option<&[u8]> {
        self.props
            .iter()
            .find(|p| p.0 == *ul)
            .map(|p| p.1.as_slice())
    }
    fn u32(&self, ul: &Ul) -> Option<u32> {
        self.get(ul)
            .and_then(|v| v.get(..4))
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

pub struct TrackFile {
    file: File,
    descriptor: Descriptor,
    asset_id: Uuid,
    edit_rate: (u32, u32),
    duration: u64,
    stereo: bool,
    key_id: Option<Uuid>,
    /// Where the essence stream is in the file: (stream offset, file offset) of each part.
    parts: Vec<(u64, u64)>,
    /// Sound in one KLV (IMF): the index counts samples, not blocks.
    clip: bool,
    index: Index,
    descriptor_sets: Vec<MetadataSet>,
    product: String,
    channel_assignment: Option<Ul>,
    mca: Option<McaLabels>,
    /// Timed text: resource id → generic stream BodySID; and the RIP (BodySID, offset) pairs.
    resource_streams: Vec<(Uuid, u32)>,
    rip: Vec<(u32, u64)>,
}

impl TrackFile {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let bad = |m: &str| Error::Invalid(m.to_string());

        // Header partition pack.
        let (key, header_pack) = read_klv_at(&mut file, 0)?;
        if key[..13] != ul::HEADER_CLOSED_COMPLETE[..13] {
            return Err(bad("does not start with an MXF header partition"));
        }
        let header_bytes = be_u64(&header_pack, 32);
        let footer_pos = be_u64(&header_pack, 24);
        let pack_len = 16 + 4 + header_pack.len() as u64;

        // Header metadata: primer, then local sets.
        let mut meta = vec![0u8; header_bytes as usize];
        file.seek(SeekFrom::Start(pack_len))?;
        file.read_exact(&mut meta)?;
        let sets = parse_sets(&meta)?;

        // Random index pack → body partition (BodySID 1).
        let mut tail = [0u8; 4];
        file.seek(SeekFrom::Start(len - 4))?;
        file.read_exact(&mut tail)?;
        let rip_len = u32::from_be_bytes(tail) as u64;
        let (_, rip) = read_klv_at(
            &mut file,
            len.checked_sub(rip_len).ok_or_else(|| bad("bad RIP"))?,
        )?;
        let rip_pairs: Vec<(u32, u64)> = rip[..rip.len() - 4]
            .as_chunks::<12>()
            .0
            .iter()
            .map(|e| (u32::from_be_bytes([e[0], e[1], e[2], e[3]]), be_u64(e, 4)))
            .collect();
        // Body partitions (BodySID 1) and index tables: in the footer, or for IMF files in
        // partitions between the essence.
        let mut parts = Vec::new();
        let mut index_buf = Vec::new();
        let mut positions: Vec<u64> = rip_pairs
            .iter()
            .filter(|r| r.0 <= 1)
            .map(|r| r.1)
            .chain([footer_pos])
            .collect();
        positions.sort_unstable();
        positions.dedup();
        for at in positions {
            let (_, pack) = read_klv_at(&mut file, at)?;
            if pack.len() < 64 {
                return Err(bad("bad partition pack"));
            }
            let after = at + 20 + pack.len() as u64;
            let (header, index) = (be_u64(&pack, 32), be_u64(&pack, 40));
            if index > 0 {
                let start = index_buf.len();
                index_buf.resize(start + index as usize, 0);
                file.seek(SeekFrom::Start(after + header))?;
                file.read_exact(&mut index_buf[start..])?;
            }
            // Interop files have no body partition: BodySID 1 is the header partition and the
            // essence follows its metadata.
            if be_u32(&pack, 60) == 1 {
                parts.push((be_u64(&pack, 52), after + header + index));
            }
        }
        let Some(&(_, essence_start)) = parts.first() else {
            return Err(bad("no body partition in the RIP"));
        };
        let index = parse_index(&index_buf)?;
        let mut essence_key = [0u8; 16];
        file.seek(SeekFrom::Start(essence_start))?;
        file.read_exact(&mut essence_key)?;
        let clip = essence_key == ul::ESSENCE_WAVE_CLIP;

        // Interpret the metadata.
        let find = |k: &Ul| sets.iter().find(|s| s.key == *k);
        let source = find(&ul::SOURCE_PACKAGE).ok_or_else(|| bad("no file package"))?;
        let asset_id = source
            .get(&prop_ul(klv::props::PACKAGE_UID))
            .and_then(klv::umid_material)
            .ok_or_else(|| bad("file package has no UMID"))?;
        let (descriptor, desc_set) =
            if let Some(d) = find(&ul::RGBA_DESCRIPTOR).or_else(|| find(&ul::CDCI_DESCRIPTOR)) {
                let rsiz = find(&ul::J2K_SUBDESCRIPTOR)
                    .and_then(|s| s.get(&dynamic::J2K_RSIZE))
                    .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
                let width = d.u32(&prop_ul(klv::props::STORED_WIDTH)).unwrap_or(0);
                let height = d.u32(&prop_ul(klv::props::STORED_HEIGHT)).unwrap_or(0);
                (
                    Descriptor::Picture {
                        width,
                        height,
                        rsiz,
                    },
                    d,
                )
            } else if let Some(d) = find(&ul::WAVE_DESCRIPTOR) {
                let rate = d
                    .u32(&prop_ul(klv::props::AUDIO_SAMPLING_RATE))
                    .unwrap_or(0);
                let channels = d.u32(&prop_ul(klv::props::CHANNEL_COUNT)).unwrap_or(0);
                let bits = d.u32(&prop_ul(klv::props::QUANTIZATION_BITS)).unwrap_or(0);
                (
                    Descriptor::Sound {
                        sample_rate: rate,
                        channels,
                        bits,
                    },
                    d,
                )
            } else if let Some(d) = find(&ul::TIMED_TEXT_DESCRIPTOR) {
                let text = |u: &Ul| d.get(u).map(decode_utf16).unwrap_or_default();
                let resource_id = d
                    .get(&dynamic::TT_RESOURCE_ID)
                    .and_then(|b| Uuid::from_slice(b).ok())
                    .unwrap_or_default();
                let resources: Vec<(Uuid, String)> = sets
                    .iter()
                    .filter(|s| s.key == ul::TIMED_TEXT_RESOURCE)
                    .filter_map(|s| {
                        let id = Uuid::from_slice(s.get(&dynamic::TT_ANCILLARY_ID)?).ok()?;
                        Some((
                            id,
                            s.get(&dynamic::TT_MIME_TYPE)
                                .map(decode_utf16)
                                .unwrap_or_default(),
                        ))
                    })
                    .collect();
                (
                    Descriptor::TimedText {
                        resource_id,
                        namespace: text(&dynamic::TT_NAMESPACE),
                        language: text(&dynamic::TT_LANGUAGES),
                        resources,
                    },
                    d,
                )
            } else if let Some(d) =
                find(&ul::IMMERSIVE_DESCRIPTOR).or_else(|| find(&ul::AUX_DATA_DESCRIPTOR))
            {
                let coding = d
                    .get(&prop_ul(klv::props::DATA_ESSENCE_CODING_IA))
                    .or_else(|| d.get(&prop_ul(klv::props::DATA_ESSENCE_CODING)))
                    .and_then(|b| b.try_into().ok())
                    .unwrap_or_default();
                let sub = find(&ul::IMMERSIVE_SUBDESCRIPTOR);
                let get = |u: &Ul| sub.and_then(|s| s.get(u));
                let short = |u: &Ul| {
                    get(u)
                        .and_then(|b| b.try_into().ok())
                        .map(u16::from_be_bytes)
                };
                (
                    if coding == ul::IMMERSIVE_CODING {
                        Descriptor::Immersive {
                            version: get(&dynamic::IA_VERSION).and_then(|b| b.first().copied()),
                            max_channels: short(&dynamic::IA_MAX_CHANNELS),
                            max_objects: short(&dynamic::IA_MAX_OBJECTS),
                            id: get(&dynamic::IA_ID).and_then(|b| Uuid::from_slice(b).ok()),
                            first_frame: sub
                                .and_then(|s| s.u32(&dynamic::IA_FIRST_FRAME))
                                .unwrap_or(0),
                            sample_rate: sub.and_then(|s| s.u32(&dynamic::IA_SAMPLE_RATE)),
                        }
                    } else {
                        Descriptor::AuxData { coding }
                    },
                    d,
                )
            } else {
                return Err(bad(
                    "no picture, sound, timed-text or auxiliary data descriptor",
                ));
            };
        let resource_streams: Vec<(Uuid, u32)> = sets
            .iter()
            .filter(|s| s.key == ul::TIMED_TEXT_RESOURCE)
            .filter_map(|s| {
                Some((
                    Uuid::from_slice(s.get(&dynamic::TT_ANCILLARY_ID)?).ok()?,
                    s.u32(&prop_ul(klv::props::BODY_SID))?,
                ))
            })
            .collect();
        let stereo = find(&ul::STEREO_SUBDESCRIPTOR).is_some();
        let edit_rate = desc_set
            .get(&prop_ul(klv::props::SAMPLE_RATE))
            .filter(|b| b.len() == 8)
            .map(|b| (be_u32(b, 0), be_u32(b, 4)))
            .unwrap_or((24, 1));
        // A stereoscopic file's descriptor rate counts eye frames: twice the edit rate.
        let edit_rate = if stereo {
            (edit_rate.0 / 2, edit_rate.1)
        } else {
            edit_rate
        };
        let duration = desc_set
            .get(&prop_ul(klv::props::CONTAINER_DURATION))
            .filter(|b| b.len() == 8)
            .map_or(0, |b| be_u64(b, 0));
        let channel_assignment = desc_set
            .get(&prop_ul(klv::props::CHANNEL_ASSIGNMENT))
            .and_then(|b| b.try_into().ok());
        let key_id = find(&ul::CRYPTO_CONTEXT)
            .and_then(|c| c.get(&dynamic::CRYPTO_KEY_ID))
            .and_then(|b| Uuid::from_slice(b).ok());
        let product = find(&ul::IDENTIFICATION)
            .and_then(|s| s.get(&prop_ul(klv::props::PRODUCT_NAME)))
            .map(decode_utf16)
            .unwrap_or_default();

        Ok(TrackFile {
            file,
            descriptor,
            asset_id,
            edit_rate,
            duration,
            stereo,
            key_id,
            parts,
            clip,
            index,
            descriptor_sets: descriptor_sets(&sets, desc_set),
            product,
            channel_assignment,
            mca: mca_labels(&sets),
            resource_streams,
            rip: rip_pairs,
        })
    }

    /// Timed text: the XML document (edit unit 0), decrypted if needed.
    pub fn timed_text_xml(&mut self, key: Option<&[u8; 16]>) -> Result<String> {
        if !matches!(self.descriptor, Descriptor::TimedText { .. }) {
            return Err(Error::Invalid("not a timed-text track file".into()));
        }
        let bytes = self.read_frame(0, key)?;
        String::from_utf8(bytes).map_err(|_| Error::Invalid("timed text is not UTF-8".into()))
    }

    /// Timed text: an ancillary resource (font) by id, decrypted if needed.
    pub fn read_resource(&mut self, id: Uuid, key: Option<&[u8; 16]>) -> Result<Vec<u8>> {
        let sid = self
            .resource_streams
            .iter()
            .find(|r| r.0 == id)
            .map(|r| r.1)
            .ok_or_else(|| Error::Invalid(format!("no resource {id}")))?;
        let pos = self
            .rip
            .iter()
            .find(|r| r.0 == sid)
            .map(|r| r.1)
            .ok_or_else(|| Error::Invalid(format!("no partition for stream {sid}")))?;
        let (_, pack) = read_klv_at(&mut self.file, pos)?;
        let (k, value) = read_klv_at(&mut self.file, pos + 20 + pack.len() as u64)?;
        if k != ul::ENCRYPTED_TRIPLET {
            return Ok(value);
        }
        let key = key.ok_or(Error::NeedsKey)?;
        // Sequence numbers continue after the XML document: resource i (0-based) is i + 2.
        let index = self
            .resource_streams
            .iter()
            .position(|r| r.1 == sid)
            .unwrap_or(0) as u64;
        decrypt_triplet(&value, key, self.asset_id, index + 2)
            .ok_or(Error::Integrity { frame: index + 1 })
    }

    /// IMF sound: `count` samples of every channel, from sample `first`.
    pub fn read_samples(&mut self, first: u64, count: u64) -> Result<Vec<u8>> {
        let Index::Constant(unit) = self.index else {
            return Err(Error::Invalid("not clip-wrapped sound".into()));
        };
        if !self.clip || first + count > self.duration {
            return Err(Error::FrameOutOfRange(first + count));
        }
        let start = self.parts[0].1;
        let mut head = [0u8; 9];
        self.file.seek(SeekFrom::Start(start + 16))?;
        self.file.read_exact(&mut head)?;
        let (_, ber) = read_ber(&head).ok_or_else(|| Error::Invalid("bad BER".into()))?;
        self.file
            .seek(SeekFrom::Start(start + 16 + ber as u64 + first * unit))?;
        let mut out = vec![0u8; (count * unit) as usize];
        self.file.read_exact(&mut out)?;
        Ok(out)
    }

    /// The essence descriptor as the file states it, followed by its sub-descriptors.
    pub fn descriptor_sets(&self) -> &[MetadataSet] {
        &self.descriptor_sets
    }

    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    pub fn asset_id(&self) -> Uuid {
        self.asset_id
    }

    pub fn edit_rate(&self) -> (u32, u32) {
        self.edit_rate
    }

    pub fn duration(&self) -> u64 {
        self.duration
    }

    /// The content key ID if the essence is encrypted.
    pub fn key_id(&self) -> Option<Uuid> {
        self.key_id
    }

    /// The writing application's product name (Identification set).
    pub fn product(&self) -> &str {
        &self.product
    }

    /// Sound: the channel configuration label, if stated.
    pub fn channel_assignment(&self) -> Option<Ul> {
        self.channel_assignment
    }

    /// Sound: the Bv2.1 multichannel audio labels, if any.
    pub fn mca(&self) -> Option<&McaLabels> {
        self.mca.as_ref()
    }

    /// True for an ST 429-10 stereoscopic file (each edit unit is a left/right pair).
    pub fn is_stereo(&self) -> bool {
        self.stereo
    }

    /// Reads edit unit `n` (0-based; the left eye of a stereoscopic file). Encrypted files
    /// need `key`; the MIC is verified.
    pub fn read_frame(&mut self, n: u64, key: Option<&[u8; 16]>) -> Result<Vec<u8>> {
        self.read_eye(n, false, key)
    }

    /// Reads one eye of edit unit `n`; `right` is ignored for 2D files.
    pub fn read_eye(&mut self, n: u64, right: bool, key: Option<&[u8; 16]>) -> Result<Vec<u8>> {
        if self.clip {
            return self.read_samples(n, 1);
        }
        if n >= self.duration {
            return Err(Error::FrameOutOfRange(n));
        }
        let offset = match &self.index {
            Index::Constant(unit) => n * unit,
            Index::Variable(offsets) => {
                *offsets.get(n as usize).ok_or(Error::FrameOutOfRange(n))?
            }
        };
        let (stream, start) = self
            .parts
            .iter()
            .rev()
            .find(|p| p.0 <= offset)
            .copied()
            .ok_or(Error::FrameOutOfRange(n))?;
        let mut at = start + (offset - stream);
        let right = right && self.stereo;
        if right {
            // The right eye's KLV follows the left eye's.
            at += klv_size_at(&mut self.file, at)?;
        }
        let (k, value) = read_klv_at(&mut self.file, at)?;
        if k != ul::ENCRYPTED_TRIPLET {
            return Ok(value);
        }
        let key = key.ok_or(Error::NeedsKey)?;
        let sequence = if self.stereo {
            n * 2 + 1 + u64::from(right)
        } else {
            n + 1
        };
        decrypt_triplet(&value, key, self.asset_id, sequence).ok_or(Error::Integrity { frame: n })
    }
}

/// Splits an encrypted triplet, decrypts it, and checks the MIC.
fn decrypt_triplet(v: &[u8], key: &[u8; 16], asset_id: Uuid, sequence: u64) -> Option<Vec<u8>> {
    let mut pos = 0;
    let mut item = || -> Option<&[u8]> {
        let (len, n) = read_ber(v.get(pos..)?)?;
        let start = pos + n;
        pos = start + len as usize;
        v.get(start..pos)
    };
    let _context = item()?;
    let pto = u64::from_be_bytes(item()?.try_into().ok()?) as usize;
    let _source_key = item()?;
    let source_len = u64::from_be_bytes(item()?.try_into().ok()?) as usize;
    let esv = item()?;
    let track_file = item()?;
    let seq = u64::from_be_bytes(item()?.try_into().ok()?);
    let mic = item()?;
    if Uuid::from_slice(track_file).ok()? != asset_id || seq != sequence {
        return None;
    }
    if !mic.is_empty() && crypto::mic(&crypto::mic_key(key), esv, asset_id, seq)[..] != *mic {
        return None;
    }
    crypto::decrypt_frame(esv, key, pto, source_len)
}

/// Total size (key + length + value) of the KLV at `pos`.
fn klv_size_at(file: &mut File, pos: u64) -> Result<u64> {
    file.seek(SeekFrom::Start(pos))?;
    let mut head = [0u8; 25];
    let got = file.read(&mut head)?;
    let (len, n) = head
        .get(16..got)
        .and_then(read_ber)
        .ok_or_else(|| Error::Invalid(format!("bad BER at {pos}")))?;
    Ok(16 + n as u64 + len)
}

fn read_klv_at(file: &mut File, pos: u64) -> Result<(Ul, Vec<u8>)> {
    file.seek(SeekFrom::Start(pos))?;
    let mut head = [0u8; 25];
    let got = file.read(&mut head)?;
    let key: Ul = head[..16]
        .try_into()
        .map_err(|_| Error::Invalid("truncated KLV".into()))?;
    let (len, n) =
        read_ber(&head[16..got]).ok_or_else(|| Error::Invalid(format!("bad BER at {pos}")))?;
    let mut value = vec![0u8; len as usize];
    file.seek(SeekFrom::Start(pos + 16 + n as u64))?;
    file.read_exact(&mut value)?;
    Ok((key, value))
}

/// Parses the primer and every local set in a header-metadata block.
fn parse_sets(meta: &[u8]) -> Result<Vec<Set>> {
    let mut primer: HashMap<u16, Ul> = HashMap::new();
    let mut sets = Vec::new();
    let mut pos = 0;
    while pos + 17 <= meta.len() {
        let key: Ul = meta[pos..pos + 16].try_into().expect("16 bytes");
        let (len, n) = read_ber(&meta[pos + 16..])
            .ok_or_else(|| Error::Invalid("bad BER in header".into()))?;
        let start = pos + 16 + n;
        let end = start + len as usize;
        let value = meta
            .get(start..end)
            .ok_or_else(|| Error::Invalid("header set overruns".into()))?;
        if key == ul::PRIMER {
            for e in value[8..].as_chunks::<18>().0.iter() {
                primer.insert(
                    u16::from_be_bytes([e[0], e[1]]),
                    e[2..].try_into().expect("16 bytes"),
                );
            }
        } else if key[4] == 0x02 && key[5] == 0x53 {
            let mut props = Vec::new();
            let mut p = 0;
            while p + 4 <= value.len() {
                let tag = u16::from_be_bytes([value[p], value[p + 1]]);
                let l = u16::from_be_bytes([value[p + 2], value[p + 3]]) as usize;
                if let (Some(ul), Some(v)) = (primer.get(&tag), value.get(p + 4..p + 4 + l)) {
                    props.push((*ul, v.to_vec()));
                }
                p += 4 + l;
            }
            sets.push(Set { key, props });
        }
        pos = end;
    }
    Ok(sets)
}

/// The essence descriptor and the sets its SubDescriptors property names, in that order.
fn descriptor_sets(sets: &[Set], main: &Set) -> Vec<Set> {
    let instance = prop_ul(klv::props::INSTANCE_UID);
    let subs = main
        .get(&dynamic::SUB_DESCRIPTORS)
        .and_then(|b| b.get(8..))
        .unwrap_or_default();
    std::iter::once(main)
        .chain(
            subs.as_chunks::<16>()
                .0
                .iter()
                .filter_map(|id| sets.iter().find(|s| s.get(&instance) == Some(id))),
        )
        .cloned()
        .collect()
}

/// The MCA label sets of a sound file's header.
fn mca_labels(sets: &[Set]) -> Option<McaLabels> {
    let label = |s: &Set| {
        let text = |u: &Ul| s.get(u).map(decode_utf16).unwrap_or_default();
        Some(McaLabel {
            dictionary_id: s.get(&dynamic::MCA_LABEL_DICTIONARY_ID)?.try_into().ok()?,
            symbol: text(&dynamic::MCA_TAG_SYMBOL),
            name: text(&dynamic::MCA_TAG_NAME),
            language: s.get(&dynamic::RFC5646_SPOKEN_LANGUAGE).map(|b| {
                String::from_utf8_lossy(b)
                    .trim_end_matches('\0')
                    .to_string()
            }),
        })
    };
    let groups: Vec<(&Set, McaLabel)> = sets
        .iter()
        .filter(|s| s.key == ul::SOUNDFIELD_GROUP_LABEL)
        .filter_map(|s| Some((s, label(s)?)))
        .collect();
    let mut channels: Vec<(u32, McaLabel, Option<usize>)> = sets
        .iter()
        .filter(|s| s.key == ul::AUDIO_CHANNEL_LABEL)
        .filter_map(|s| {
            let group = s.get(&dynamic::SOUNDFIELD_GROUP_LINK_ID).and_then(|link| {
                groups
                    .iter()
                    .position(|(g, _)| g.get(&dynamic::MCA_LINK_ID) == Some(link))
            });
            Some((s.u32(&dynamic::MCA_CHANNEL_ID)?, label(s)?, group))
        })
        .collect();
    channels.sort_by_key(|c| c.0);
    (!groups.is_empty() || !channels.is_empty()).then(|| McaLabels {
        soundfields: groups.into_iter().map(|g| g.1).collect(),
        channels,
    })
}

/// Index segments use only static tags, so they're parsed by tag directly. Segments come in order.
fn parse_index(buf: &[u8]) -> Result<Index> {
    let mut offsets = Vec::new();
    let mut constant = None;
    let mut pos = 0;
    while pos + 20 <= buf.len() {
        let (len, n) =
            read_ber(&buf[pos + 16..]).ok_or_else(|| Error::Invalid("bad index BER".into()))?;
        let value = &buf[pos + 16 + n..pos + 16 + n + len as usize];
        let mut p = 0;
        while p + 4 <= value.len() {
            let tag = u16::from_be_bytes([value[p], value[p + 1]]);
            let l = u16::from_be_bytes([value[p + 2], value[p + 3]]) as usize;
            let v = &value[p + 4..p + 4 + l];
            match tag {
                0x3f05 if be_u32(v, 0) > 0 => constant = Some(be_u32(v, 0) as u64),
                0x3f0a => {
                    let size = be_u32(v, 4) as usize;
                    offsets.extend(v[8..].chunks_exact(size.max(1)).map(|e| be_u64(e, 3)));
                }
                _ => {}
            }
            p += 4 + l;
        }
        pos += 16 + n + len as usize;
    }
    Ok(match constant {
        Some(unit) => Index::Constant(unit),
        None => Index::Variable(offsets),
    })
}

fn prop_ul(p: klv::Prop) -> Ul {
    match p {
        klv::Prop::Static(_, ul) | klv::Prop::Dynamic(ul) => ul,
    }
}

fn be_u32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn be_u64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}
