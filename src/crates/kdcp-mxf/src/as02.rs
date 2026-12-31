//! IMF track files (SMPTE ST 2067-5, known as AS-02): OP1a files with one essence track.
//!
//! Layout, as asdcplib's `as-02-wrap` writes it:
//! - header partition, padded to 16 KiB, written last over a placeholder;
//! - pictures: one KLV per frame, in body partitions of a minute each. After each comes a
//!   partition with its index table, so a reader never scans the essence;
//! - sound: a single KLV with every sample (clip wrapping), edit units of one sample;
//! - timed text: a single KLV with the XML document;
//! - an empty footer partition and the random index pack.
//!
//! IMF files are written in the clear.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kdcp_core::{IdGen, RandomIds, Timestamp, Uuid};

use crate::klv::{
    self, Bytes, LocalSet, Primer, Prop, batch, props as p, put_klv, rational, u8v, u16v, u32v,
    u64v, umid, utf16,
};
use crate::mca::McaLabels;
use crate::metadata::{
    J2kHeader, j2k_subdescriptor, mca_sets, package, product_version, sequence, track_number,
    track_set,
};
use crate::ul::{self, Ul, dynamic};
use crate::writer::{PRODUCT_UID, Summary};
use crate::{Error, Result};

const HEADER_SIZE: u64 = 16_384;
const PARTITION_PACK_LEN: u64 = 140;
const BODY_SID: u32 = 1;
const INDEX_SID: u32 = 129;
/// Sound: `87` and seven bytes of length, patched when the size is known.
const CLIP_BER_LEN: u64 = 8;
const SECONDS_PER_PARTITION: u64 = 60;

/// The colour of an IMF picture track file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImfColour {
    /// ITU-R BT.709 (ST 2067-21 "COLOR.3").
    Bt709,
    /// ITU-R BT.2020, standard dynamic range ("COLOR.5").
    Bt2020,
}

impl ImfColour {
    /// (transfer characteristic, coding equations, primaries)
    fn labels(self) -> (Ul, Ul, Ul) {
        match self {
            ImfColour::Bt709 => (ul::TRANSFER_BT709, ul::EQUATIONS_BT709, ul::PRIMARIES_BT709),
            ImfColour::Bt2020 => (
                ul::TRANSFER_BT2020,
                ul::EQUATIONS_BT2020,
                ul::PRIMARIES_BT2020,
            ),
        }
    }
}

/// How an IMF picture stores its samples. The size and depth come from the first codestream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImfSamples {
    /// R'G'B', full range.
    Rgb,
    /// Y'CbCr, video range, chroma at the position of the left luma sample.
    YCbCr,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ImfEssence {
    /// JPEG2000, one codestream per [`ImfTrackFileWriter::write`].
    Picture {
        edit_rate: (u32, u32),
        samples: ImfSamples,
        colour: ImfColour,
    },
    /// 24-bit PCM: each write appends any number of whole samples.
    Sound {
        sample_rate: u32,
        channels: u32,
        /// The picture this sound belongs to.
        picture_rate: (u32, u32),
        /// One soundfield group and its channels.
        mca: McaLabels,
        /// What the MCA labels call the programme and its version.
        title: String,
        title_version: String,
        /// ST 377-41 symbols, e.g. `PRM` (primary) and `FCMP` (full composite mix).
        content_kind: String,
        element_kind: String,
    },
    /// An IMSC1 text document, written once.
    TimedText {
        edit_rate: (u32, u32),
        duration: u64,
        resource_id: Uuid,
        namespace: String,
        /// RFC 5646.
        language: String,
    },
}

#[derive(Clone)]
pub struct ImfWriterOptions {
    pub asset_id: Uuid,
    pub created: Timestamp,
    pub company: String,
    pub product: String,
    pub version: String,
    pub ids: Arc<dyn IdGen>,
}

impl Default for ImfWriterOptions {
    fn default() -> Self {
        ImfWriterOptions {
            asset_id: Uuid::new_v4(),
            created: Timestamp::now(),
            company: "Ketcom".into(),
            product: "KDCP".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            ids: Arc::new(RandomIds),
        }
    }
}

pub struct ImfTrackFileWriter {
    file: BufWriter<File>,
    path: PathBuf,
    essence: ImfEssence,
    options: ImfWriterOptions,
    /// Bytes written to the file.
    pos: u64,
    /// Bytes of essence stream before the current body partition, and in it.
    stream_before: u64,
    stream_here: u64,
    /// Every partition after the header: (BodySID, offset).
    partitions: Vec<(u32, u64)>,
    /// Stream offsets of the frames in the current body partition.
    offsets: Vec<u64>,
    /// Edit units written in all.
    written: u64,
    j2k: Option<J2kHeader>,
}

impl ImfTrackFileWriter {
    pub fn create(path: &Path, essence: ImfEssence, options: ImfWriterOptions) -> Result<Self> {
        let mut file = BufWriter::with_capacity(1 << 20, File::create(path)?);
        file.write_all(&[0u8; HEADER_SIZE as usize])?;
        let mut w = ImfTrackFileWriter {
            file,
            path: path.to_path_buf(),
            essence,
            options,
            pos: HEADER_SIZE,
            stream_before: 0,
            stream_here: 0,
            partitions: Vec::new(),
            offsets: Vec::new(),
            written: 0,
            j2k: None,
        };
        w.start_body()?;
        if matches!(w.essence, ImfEssence::Sound { .. }) {
            w.put(&ul::ESSENCE_WAVE_CLIP)?;
            w.put(&clip_ber(0))?;
        }
        Ok(w)
    }

    fn put(&mut self, bytes: &[u8]) -> Result<()> {
        self.file.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(())
    }

    fn partition(&mut self, key: &Ul, index_bytes: u64, body_sid: u32) -> Result<()> {
        let pack = partition_pack(
            key,
            &Partition {
                this: self.pos,
                previous: self.partitions.last().map_or(0, |p| p.1),
                index_bytes,
                body_offset: if body_sid == 0 { 0 } else { self.stream_before },
                body_sid,
                ..Partition::default()
            },
            &self.containers(),
        );
        self.partitions.push((body_sid, self.pos));
        self.put(&pack)
    }

    fn start_body(&mut self) -> Result<()> {
        self.stream_before += self.stream_here;
        self.stream_here = 0;
        self.partition(&ul::BODY_CLOSED_COMPLETE, 0, BODY_SID)
    }

    /// The index table of what the current body partition holds, in a partition of its own.
    fn end_body(&mut self) -> Result<()> {
        let index = self.index_segment();
        self.partition(&ul::BODY_CLOSED_COMPLETE, index.len() as u64, 0)?;
        self.put(&index)?;
        self.offsets.clear();
        Ok(())
    }

    /// Appends a frame, samples, or the document.
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        let key = match &self.essence {
            ImfEssence::Picture { edit_rate, .. } => {
                let per_partition =
                    SECONDS_PER_PARTITION * u64::from(edit_rate.0.div_ceil(edit_rate.1.max(1)));
                let header = J2kHeader::parse(data)
                    .ok_or_else(|| Error::Invalid("a frame is not a JPEG2000 codestream".into()))?;
                match &self.j2k {
                    None => self.j2k = Some(header),
                    Some(first) if *first != header => {
                        return Err(Error::Invalid(
                            "every frame of a track file needs the same JPEG2000 parameters".into(),
                        ));
                    }
                    Some(_) => {}
                }
                if self.offsets.len() as u64 == per_partition {
                    self.end_body()?;
                    self.start_body()?;
                }
                ul::ESSENCE_J2K
            }
            ImfEssence::Sound { channels, .. } => {
                let align = *channels as usize * 3;
                if !data.len().is_multiple_of(align) {
                    return Err(Error::Invalid("sound must be whole 24-bit samples".into()));
                }
                self.written += (data.len() / align) as u64;
                self.stream_here += data.len() as u64;
                return self.put(data);
            }
            ImfEssence::TimedText { .. } => {
                if self.written > 0 {
                    return Err(Error::Invalid(
                        "a timed-text file holds exactly one XML document".into(),
                    ));
                }
                ul::ESSENCE_TIMED_TEXT
            }
        };
        self.offsets.push(self.stream_before + self.stream_here);
        let mut klv = Vec::with_capacity(16 + 9);
        klv.extend_from_slice(&key);
        klv.extend_from_slice(&klv::ber(data.len()));
        self.put(&klv)?;
        self.put(data)?;
        self.stream_here += (klv.len() + data.len()) as u64;
        self.written += 1;
        Ok(())
    }

    /// Writes the last index, the footer and the header.
    pub fn finish(mut self) -> Result<Summary> {
        if self.written == 0 {
            return Err(Error::Invalid("no essence was written".into()));
        }
        self.end_body()?;
        let duration = match &self.essence {
            ImfEssence::TimedText { duration, .. } => *duration,
            _ => self.written,
        };
        let footer = self.pos;
        self.partition(&ul::FOOTER_COMPLETE, 0, 0)?;
        let mut rip = Bytes::default().u32(0).u64(0);
        for (sid, at) in &self.partitions {
            rip = rip.u32(*sid).u64(*at);
        }
        let len = 16 + 4 + rip.0.len() as u32 + 4;
        let mut out = Vec::new();
        put_klv(&mut out, &ul::RIP, &rip.u32(len).0);
        self.put(&out)?;

        let meta = self.metadata(duration);
        let header_bytes = HEADER_SIZE - PARTITION_PACK_LEN;
        let fill = (header_bytes as usize)
            .checked_sub(meta.len() + 20)
            .ok_or(Error::HeaderTooLarge(meta.len()))?;
        let mut header = partition_pack(
            &ul::HEADER_CLOSED_COMPLETE,
            &Partition {
                header_bytes,
                footer,
                ..Partition::default()
            },
            &self.containers(),
        );
        header.extend_from_slice(&meta);
        put_klv(&mut header, &ul::FILL, &vec![0u8; fill]);
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header)?;
        // Every partition names the footer, which only now has a place.
        for (_, at) in &self.partitions {
            self.file.seek(SeekFrom::Start(at + 20 + 24))?;
            self.file.write_all(&footer.to_be_bytes())?;
        }
        if matches!(self.essence, ImfEssence::Sound { .. }) {
            let at = HEADER_SIZE + PARTITION_PACK_LEN + 16;
            self.file.seek(SeekFrom::Start(at))?;
            self.file.write_all(&clip_ber(self.stream_here))?;
        }
        self.file.flush()?;
        Ok(Summary {
            path: self.path,
            asset_id: self.options.asset_id,
            duration,
            size: self.pos,
            key_id: None,
        })
    }

    /// The rate edit units count in: samples for sound.
    fn edit_rate(&self) -> (u32, u32) {
        match &self.essence {
            ImfEssence::Picture { edit_rate, .. } | ImfEssence::TimedText { edit_rate, .. } => {
                *edit_rate
            }
            ImfEssence::Sound { sample_rate, .. } => (*sample_rate, 1),
        }
    }

    fn container(&self) -> Ul {
        match &self.essence {
            ImfEssence::Picture { .. } => ul::GC_JPEG2000_P1,
            ImfEssence::Sound { .. } => ul::GC_WAVE_CLIP,
            ImfEssence::TimedText { .. } => ul::GC_TIMED_TEXT,
        }
    }

    fn containers(&self) -> [Ul; 2] {
        match &self.essence {
            ImfEssence::Sound { .. } => [self.container(), ul::GC_MULTIPLE],
            _ => [ul::GC_MULTIPLE, self.container()],
        }
    }

    fn index_segment(&self) -> Vec<u8> {
        let mut primer = Primer::default(); // static tags only; the header's primer has them
        let rate = self.edit_rate();
        let (start, duration, unit) = match &self.essence {
            ImfEssence::Picture { .. } => {
                let n = self.offsets.len() as u64;
                (self.written - n, n, 0)
            }
            ImfEssence::Sound { channels, .. } => (0, self.written, channels * 3),
            ImfEssence::TimedText { duration, .. } => (0, *duration, 0),
        };
        let mut s = LocalSet::new(ul::INDEX_SEGMENT, self.options.ids.new_uuid(), &mut primer);
        s.prop(&mut primer, p::INDEX_EDIT_RATE, &rational(rate.0, rate.1))
            .prop(&mut primer, p::INDEX_START, &u64v(start))
            .prop(&mut primer, p::INDEX_DURATION, &u64v(duration))
            .prop(&mut primer, p::EDIT_UNIT_BYTE_COUNT, &u32v(unit))
            .prop(&mut primer, p::INDEX_SID, &u32v(INDEX_SID))
            .prop(&mut primer, p::BODY_SID, &u32v(BODY_SID))
            .prop(&mut primer, p::SLICE_COUNT, &u8v(0))
            .prop(&mut primer, p::POS_TABLE_COUNT, &u8v(0));
        if unit == 0 {
            s.prop(&mut primer, p::DELTA_ENTRIES, &batch(&[[0u8; 6]], 6));
        }
        let entries: Vec<[u8; 11]> = self
            .offsets
            .iter()
            .map(|off| {
                let mut e = [0u8; 11];
                e[2] = 0x80; // random access point
                e[3..].copy_from_slice(&off.to_be_bytes());
                e
            })
            .collect();
        s.prop(&mut primer, p::INDEX_ENTRIES, &batch(&entries, 11));
        let mut out = Vec::new();
        s.finish(&mut out);
        out
    }

    fn metadata(&self, duration: u64) -> Vec<u8> {
        let o = &self.options;
        let id = || o.ids.new_uuid();
        let refs = |ids: &[Uuid]| batch(&ids.iter().map(|u| *u.as_bytes()).collect::<Vec<_>>(), 16);
        let mut primer = Primer::default();
        let primer = &mut primer;
        let mut sets = Vec::new();
        let ts = klv::timestamp(o.created);
        let rate = self.edit_rate();
        let edit_rate = rational(rate.0, rate.1);
        let length = u64v(duration);
        let (data_def, key, package_name, track_name) = match &self.essence {
            ImfEssence::Picture { .. } => (
                ul::DATA_DEF_PICTURE,
                ul::ESSENCE_J2K,
                "File Package: SMPTE ST 422 / ST 2067-5 frame wrapping of JPEG 2000 codestreams",
                "Image Track",
            ),
            ImfEssence::Sound { .. } => (
                ul::DATA_DEF_SOUND,
                ul::ESSENCE_WAVE_CLIP,
                "File Package: SMPTE ST 382 / ST 2067-5 clip wrapping of wave audio",
                "Sound Track",
            ),
            ImfEssence::TimedText { .. } => (
                ul::DATA_DEF_TIMED_TEXT,
                ul::ESSENCE_TIMED_TEXT,
                "File Package: SMPTE ST 429-5 / ST 2067-5 clip wrapping of IMF Timed Text data",
                "Data Track",
            ),
        };
        let [ident, storage, container_data, material, source, descriptor] = [(); 6].map(|()| id());
        let source_umid = umid(o.asset_id);

        let mut s = LocalSet::new(ul::PREFACE, id(), primer);
        s.prop(primer, p::LAST_MODIFIED, &ts)
            .prop(primer, p::VERSION, &u16v(0x0103))
            .prop(primer, p::OBJECT_MODEL_VERSION, &u32v(1))
            .prop(primer, p::PRIMARY_PACKAGE, source.as_bytes())
            .prop(primer, p::IDENTIFICATIONS, &refs(&[ident]))
            .prop(primer, p::CONTENT_STORAGE, storage.as_bytes())
            .prop(primer, p::OPERATIONAL_PATTERN, &ul::OP_1A)
            .prop(
                primer,
                p::ESSENCE_CONTAINERS,
                &batch(&self.containers(), 16),
            )
            .prop(primer, p::DM_SCHEMES, &batch::<Ul>(&[], 16));
        s.finish(&mut sets);

        let version = product_version(&o.version);
        let mut s = LocalSet::new(ul::IDENTIFICATION, ident, primer);
        s.prop(primer, p::THIS_GENERATION, id().as_bytes())
            .prop(primer, p::COMPANY_NAME, &utf16(&o.company))
            .prop(primer, p::PRODUCT_NAME, &utf16(&o.product))
            .prop(primer, p::PRODUCT_VERSION, &version)
            .prop(primer, p::VERSION_STRING, &utf16(&o.version))
            .prop(primer, p::PRODUCT_UID, PRODUCT_UID.as_bytes())
            .prop(primer, p::MODIFICATION_DATE, &ts)
            .prop(primer, p::TOOLKIT_VERSION, &version)
            .prop(primer, p::PLATFORM, &utf16("unix"));
        s.finish(&mut sets);

        let mut s = LocalSet::new(ul::CONTENT_STORAGE, storage, primer);
        s.prop(primer, p::PACKAGES, &refs(&[material, source]))
            .prop(primer, p::ESSENCE_CONTAINER_DATA, &refs(&[container_data]));
        s.finish(&mut sets);
        let mut s = LocalSet::new(ul::ESSENCE_CONTAINER_DATA, container_data, primer);
        s.prop(primer, p::LINKED_PACKAGE, &source_umid)
            .prop(primer, p::INDEX_SID, &u32v(INDEX_SID))
            .prop(primer, p::BODY_SID, &u32v(BODY_SID));
        s.finish(&mut sets);

        // Each package has the one track; the material package's refers to the file package's.
        for (set, instance, package_umid, name, number, clip_source, clip_track) in [
            (
                ul::MATERIAL_PACKAGE,
                material,
                umid(id()),
                "Material Package",
                0,
                source_umid,
                1,
            ),
            (
                ul::SOURCE_PACKAGE,
                source,
                source_umid,
                package_name,
                track_number(&key),
                [0; 32],
                0,
            ),
        ] {
            let (track, seq, clip) = (id(), id(), id());
            package(
                &mut sets,
                primer,
                set,
                instance,
                &package_umid,
                name,
                &ts,
                &[track],
                (set == ul::SOURCE_PACKAGE).then_some(descriptor),
            );
            track_set(
                &mut sets, primer, track, 1, number, track_name, seq, &edit_rate,
            );
            sequence(&mut sets, primer, seq, data_def, &length, clip);
            let mut s = LocalSet::new(ul::SOURCE_CLIP, clip, primer);
            s.prop(primer, p::DATA_DEFINITION, &data_def)
                .prop(primer, p::DURATION, &length)
                .prop(primer, p::START_POSITION, &u64v(0))
                .prop(primer, p::SOURCE_PACKAGE_ID, &clip_source)
                .prop(primer, p::SOURCE_TRACK_ID, &u32v(clip_track));
            s.finish(&mut sets);
        }

        self.descriptor(&mut sets, primer, descriptor, &edit_rate, &length, &id);

        // The primer also covers the index tables.
        for prop in [
            p::EDIT_UNIT_BYTE_COUNT,
            p::SLICE_COUNT,
            p::INDEX_ENTRIES,
            p::INDEX_EDIT_RATE,
            p::INDEX_START,
            p::INDEX_DURATION,
            p::POS_TABLE_COUNT,
        ] {
            primer.tag(prop);
        }
        if !matches!(self.essence, ImfEssence::Sound { .. }) {
            primer.tag(p::DELTA_ENTRIES);
        }
        let mut out = primer.to_klv();
        out.extend_from_slice(&sets);
        out
    }

    fn descriptor(
        &self,
        sets: &mut Vec<u8>,
        primer: &mut Primer,
        instance: Uuid,
        edit_rate: &[u8],
        duration: &[u8],
        id: &dyn Fn() -> Uuid,
    ) {
        let refs = |ids: &[Uuid]| batch(&ids.iter().map(|u| *u.as_bytes()).collect::<Vec<_>>(), 16);
        let d = Prop::Dynamic;
        let file = |s: &mut LocalSet, primer: &mut Primer, subs: &[Uuid]| {
            if !subs.is_empty() {
                s.prop(primer, d(dynamic::SUB_DESCRIPTORS), &refs(subs));
            }
            s.prop(primer, p::LINKED_TRACK_ID, &u32v(1))
                .prop(primer, p::SAMPLE_RATE, edit_rate)
                .prop(primer, p::CONTAINER_DURATION, duration)
                .prop(primer, p::ESSENCE_CONTAINER, &self.container());
        };
        match &self.essence {
            ImfEssence::Picture {
                samples, colour, ..
            } => {
                let j2k = self.j2k.as_ref().expect("a frame was written");
                let depth = j2k.components.first().map_or(8, |c| (c[0] & 0x7f) + 1);
                let (transfer, equations, primaries) = colour.labels();
                let sub = id();
                let set = match samples {
                    ImfSamples::Rgb => ul::RGBA_DESCRIPTOR,
                    ImfSamples::YCbCr => ul::CDCI_DESCRIPTOR,
                };
                let mut s = LocalSet::new(set, instance, primer);
                file(&mut s, primer, &[sub]);
                let g = gcd(j2k.width, j2k.height);
                // The first active line in its interface standard (ST 274 for 1080p); the larger
                // sizes have no line numbers. 0: no second field.
                let line = if (j2k.width, j2k.height) == (1920, 1080) {
                    42
                } else {
                    0
                };
                s.prop(primer, p::FRAME_LAYOUT, &u8v(0))
                    .prop(primer, p::VIDEO_LINE_MAP, &batch(&[u32v(line), u32v(0)], 4))
                    .prop(primer, p::STORED_WIDTH, &u32v(j2k.width))
                    .prop(primer, p::STORED_HEIGHT, &u32v(j2k.height))
                    .prop(
                        primer,
                        p::ASPECT_RATIO,
                        &rational(j2k.width / g, j2k.height / g),
                    )
                    .prop(primer, p::PICTURE_CODING, &picture_coding(j2k.rsiz))
                    .prop(primer, p::TRANSFER, &transfer)
                    .prop(primer, p::COLOUR_PRIMARIES, &primaries);
                let mut layout = [0u8; 16];
                match samples {
                    ImfSamples::Rgb => {
                        layout[..6].copy_from_slice(&[b'R', depth, b'G', depth, b'B', depth]);
                        s.prop(primer, p::COMPONENT_MAX_REF, &u32v((1u32 << depth) - 1))
                            .prop(primer, p::COMPONENT_MIN_REF, &u32v(0))
                            .prop(primer, p::SCANNING_DIRECTION, &u8v(0))
                            .prop(primer, p::PIXEL_LAYOUT, &layout);
                    }
                    ImfSamples::YCbCr => {
                        layout[..6].copy_from_slice(&[b'Y', depth, b'U', depth, b'V', depth]);
                        let step = 1u32 << (depth - 8);
                        let [_, h, v] = j2k.components.get(1).copied().unwrap_or([0, 1, 1]);
                        s.prop(primer, p::CODING_EQUATIONS, &equations)
                            .prop(primer, p::COMPONENT_DEPTH, &u32v(depth.into()))
                            .prop(primer, p::H_SUBSAMPLING, &u32v(h.into()))
                            .prop(primer, p::V_SUBSAMPLING, &u32v(v.into()))
                            .prop(primer, p::COLOUR_SITING, &u8v(0))
                            .prop(primer, p::BLACK_REF, &u32v(16 * step))
                            .prop(primer, p::WHITE_REF, &u32v(235 * step))
                            .prop(primer, p::COLOUR_RANGE, &u32v(224 * step + 1));
                    }
                }
                s.finish(sets);
                j2k_subdescriptor(sets, primer, sub, j2k, Some(&layout));
            }
            ImfEssence::Sound {
                sample_rate,
                channels,
                picture_rate,
                mca,
                title,
                title_version,
                content_kind,
                element_kind,
            } => {
                let groups: Vec<(Uuid, Uuid)> =
                    mca.soundfields.iter().map(|_| (id(), id())).collect();
                let labelled: Vec<Uuid> = mca.channels.iter().map(|_| id()).collect();
                let subs: Vec<Uuid> = groups.iter().map(|g| g.0).chain(labelled.clone()).collect();
                let align = channels * 3;
                let mut s = LocalSet::new(ul::WAVE_DESCRIPTOR, instance, primer);
                file(&mut s, primer, &subs);
                s.prop(primer, p::AUDIO_SAMPLING_RATE, &rational(*sample_rate, 1))
                    .prop(primer, p::LOCKED, &u8v(0))
                    .prop(primer, p::CHANNEL_COUNT, &u32v(*channels))
                    .prop(primer, p::QUANTIZATION_BITS, &u32v(24))
                    .prop(primer, p::BLOCK_ALIGN, &u16v(align as u16))
                    .prop(primer, p::AVG_BPS, &u32v(align * sample_rate))
                    .prop(primer, p::CHANNEL_ASSIGNMENT, &ul::CHANNELS_IMF_MCA)
                    .prop(
                        primer,
                        d(dynamic::REFERENCE_IMAGE_EDIT_RATE),
                        &rational(picture_rate.0, picture_rate.1),
                    );
                s.finish(sets);
                mca_sets(
                    sets,
                    primer,
                    mca,
                    &groups,
                    &labelled,
                    &[
                        (dynamic::MCA_TITLE, title.as_str()),
                        (dynamic::MCA_TITLE_VERSION, title_version.as_str()),
                        (dynamic::MCA_CONTENT_KIND, content_kind.as_str()),
                        (dynamic::MCA_ELEMENT_KIND, element_kind.as_str()),
                    ],
                    id,
                );
            }
            ImfEssence::TimedText {
                resource_id,
                namespace,
                language,
                ..
            } => {
                let mut s = LocalSet::new(ul::TIMED_TEXT_DESCRIPTOR, instance, primer);
                file(&mut s, primer, &[]);
                s.prop(primer, p::DATA_ESSENCE_CODING, &[0u8; 16])
                    .prop(primer, d(dynamic::TT_RESOURCE_ID), resource_id.as_bytes())
                    .prop(primer, d(dynamic::TT_UCS_ENCODING), &utf16("UTF-8"))
                    .prop(primer, d(dynamic::TT_NAMESPACE), &utf16(namespace))
                    .prop(primer, d(dynamic::TT_LANGUAGES), &utf16(language));
                s.finish(sets);
            }
        }
    }
}

/// The PictureEssenceCoding label of an IMF JPEG2000 profile (Rsiz `P S M`: profile 4–6 lossy or
/// 7–9 reversible for 2K, 4K and 8K; sublevel; main level). Labels are numbered through each
/// main level's sublevels: levels 1–4 have 1, 1, 1 and 2 of them, and so on upwards.
fn picture_coding(rsiz: u16) -> Ul {
    /// Number of each main level's sublevel 0.
    const MAIN: [u8; 12] = [
        0, 0x02, 0x04, 0x06, 0x08, 0x0b, 0x0f, 0x14, 0x1a, 0x21, 0x29, 0x32,
    ];
    let mut label = ul::J2K_2K_PROFILE;
    label[7] = 0x0d;
    label[14] = (rsiz >> 8).saturating_sub(2) as u8;
    label[15] = MAIN.get(usize::from(rsiz & 0xf)).copied().unwrap_or(0) + (rsiz >> 4 & 0xf) as u8;
    label
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a.max(1) } else { gcd(b, a % b) }
}

fn clip_ber(len: u64) -> [u8; CLIP_BER_LEN as usize] {
    let mut b = len.to_be_bytes();
    b[0] = 0x87;
    b
}

#[derive(Default)]
struct Partition {
    this: u64,
    previous: u64,
    footer: u64,
    header_bytes: u64,
    index_bytes: u64,
    body_offset: u64,
    body_sid: u32,
}

fn partition_pack(key: &Ul, at: &Partition, containers: &[Ul; 2]) -> Vec<u8> {
    let value = Bytes::default()
        .u16(1)
        .u16(3) // ST 377-1:2011
        .u32(1) // KAG size
        .u64(at.this)
        .u64(at.previous)
        .u64(at.footer)
        .u64(at.header_bytes)
        .u64(at.index_bytes)
        .u32(if at.index_bytes > 0 { INDEX_SID } else { 0 })
        .u64(at.body_offset)
        .u32(at.body_sid)
        .raw(&ul::OP_1A)
        .raw(&batch(containers, 16))
        .0;
    let mut out = Vec::new();
    put_klv(&mut out, key, &value);
    debug_assert_eq!(out.len() as u64, PARTITION_PACK_LEN);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_labels_match_the_smpte_register() {
        let tail = |rsiz| {
            let l = picture_coding(rsiz);
            assert_eq!(
                l[..14],
                ul::J2K_2K_PROFILE.map(|b| if b == 9 { 0x0d } else { b })[..14]
            );
            (l[14], l[15])
        };
        assert_eq!(tail(0x0413), (0x02, 0x07)); // 2K lossy 3_1
        assert_eq!(tail(0x0435), (0x02, 0x0e)); // 2K lossy 5_3
        assert_eq!(tail(0x0536), (0x03, 0x12)); // 4K lossy 6_3
        assert_eq!(tail(0x0703), (0x05, 0x06)); // 2K reversible 3_0
        assert_eq!(tail(0x0806), (0x06, 0x0f)); // 4K reversible 6_0
        assert_eq!(tail(0x090a), (0x07, 0x29)); // 8K reversible 10_0
    }
}
