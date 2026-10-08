//! Streaming track-file writer.
//!
//! Layout (offsets in bytes):
//! - `0`: header partition pack + primer + header metadata + fill, exactly 16 384 bytes.
//!   Written last, once the duration is known, over a zeroed placeholder.
//! - `16 384`: body partition pack (BodySID 1), then one KLV (or encrypted triplet) per frame.
//! - footer partition pack, index table segment(s) (IndexSID 129), random index pack.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kdcp_core::{FrameRate, IdGen, RandomIds, Timestamp, Uuid};

use crate::crypto::{self, ContentKey};
use crate::klv::{
    self, BER_LEN, Bytes, LocalSet, Primer, batch, props as p, put_klv, rational, u8v, u32v, u64v,
};
use crate::metadata::{self, DescriptorInfo, EncryptionInfo, HeaderInfo, J2kHeader};
use crate::ul::{self, Ul};
use crate::{Error, Result};

const HEADER_SIZE: u64 = 16_384;
const PARTITION_PACK_LEN: usize = 16 + BER_LEN + 88 + 2 * 16; // with two essence container labels
const INDEX_SID: u32 = 129;
const BODY_SID: u32 = 1;
/// Index entries per segment: the entry array must fit a 2-byte local-set length.
const ENTRIES_PER_SEGMENT: usize = 4096;

/// What kind of essence a track file holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Essence {
    /// JPEG2000 frames (ST 429-4). Image parameters are read from the first codestream.
    Picture(PictureInfo),
    /// 24-bit PCM, one block per edit unit (ST 429-3 / ST 382).
    Sound(SoundInfo),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PictureInfo {
    pub edit_rate: FrameRate,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SoundInfo {
    pub edit_rate: FrameRate,
    pub sample_rate: u32,
    pub channels: u32,
    /// SMPTE 429-2 channel configuration label, e.g. [`ul::CHANNELS_51`]. Ignored when
    /// `mca` is set (MCA files always use Wild Track).
    pub channel_assignment: Option<Ul>,
    /// Bv2.1 MCA labels.
    pub mca: Option<crate::mca::Mca>,
}

#[derive(Clone)]
pub struct WriterOptions {
    /// Track file (asset) UUID, referenced by the CPL and PKL.
    pub asset_id: Uuid,
    /// Encrypt with this key (ST 429-6). `None` writes plaintext.
    pub key: Option<ContentKey>,
    pub created: Timestamp,
    pub company: String,
    pub product: String,
    pub version: String,
    /// Source of instance UIDs; tests pass `SequentialIds` for reproducible files.
    pub ids: Arc<dyn IdGen>,
}

impl Default for WriterOptions {
    fn default() -> Self {
        WriterOptions {
            asset_id: Uuid::new_v4(),
            key: None,
            created: Timestamp::now(),
            company: "Ketcom".into(),
            product: "KDCP".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            ids: Arc::new(RandomIds),
        }
    }
}

/// Facts about a finished track file, for the CPL and PKL.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub path: PathBuf,
    pub asset_id: Uuid,
    pub duration: u64,
    pub size: u64,
    pub key_id: Option<Uuid>,
}

struct Crypt {
    key: ContentKey,
    mic_key: [u8; 16],
    context_id: Uuid,
}

pub struct TrackFileWriter {
    file: BufWriter<File>,
    path: PathBuf,
    essence: Essence,
    options: WriterOptions,
    crypt: Option<Crypt>,
    /// Offset of each frame's KLV within the essence stream (after the body partition pack).
    offsets: Vec<u64>,
    stream_pos: u64,
    j2k: Option<J2kHeader>,
    /// Sound: every edit unit must be the same size for the constant-bytes index.
    sound_unit: Option<u64>,
}

impl TrackFileWriter {
    pub fn create(path: &Path, essence: Essence, options: WriterOptions) -> Result<Self> {
        let mut file = BufWriter::new(File::create(path)?);
        file.write_all(&vec![0u8; HEADER_SIZE as usize])?; // header placeholder
        let crypt = options.key.clone().map(|key| Crypt {
            mic_key: crypto::mic_key(&key.key),
            key,
            context_id: options.ids.new_uuid(),
        });
        let mut w = TrackFileWriter {
            file,
            path: path.to_path_buf(),
            essence,
            options,
            crypt,
            offsets: Vec::new(),
            stream_pos: 0,
            j2k: None,
            sound_unit: None,
        };
        let containers = w.containers();
        let body = partition_pack(
            &ul::BODY_CLOSED_COMPLETE,
            HEADER_SIZE,
            0,
            0,
            0,
            0,
            0,
            BODY_SID,
            &containers,
        );
        w.file.write_all(&body)?;
        Ok(w)
    }

    /// Appends one edit unit: a JPEG2000 codestream, or one frame's worth of PCM.
    pub fn write_frame(&mut self, data: &[u8]) -> Result<()> {
        let essence_key = match &self.essence {
            Essence::Picture(_) => {
                if self.j2k.is_none() {
                    self.j2k = Some(J2kHeader::parse(data).ok_or_else(|| {
                        Error::Invalid("first picture frame is not a JPEG2000 codestream".into())
                    })?);
                }
                ul::ESSENCE_J2K
            }
            Essence::Sound(_) => ul::ESSENCE_WAVE,
        };
        let mut packet = Vec::with_capacity(data.len() + 200);
        match &self.crypt {
            None => put_klv(&mut packet, &essence_key, data),
            Some(c) => {
                let sequence = self.offsets.len() as u64 + 1;
                let esv = crypto::encrypt_frame(data, &c.key.key, rand::random(), 0);
                let mic = crypto::mic(&c.mic_key, &esv, self.options.asset_id, sequence);
                let mut v = Vec::with_capacity(esv.len() + 160);
                v.extend_from_slice(&klv::ber4(16));
                v.extend_from_slice(c.context_id.as_bytes());
                v.extend_from_slice(&klv::ber4(8));
                v.extend_from_slice(&0u64.to_be_bytes()); // plaintext offset
                v.extend_from_slice(&klv::ber4(16));
                v.extend_from_slice(&essence_key);
                v.extend_from_slice(&klv::ber4(8));
                v.extend_from_slice(&(data.len() as u64).to_be_bytes());
                v.extend_from_slice(&klv::ber(esv.len()));
                v.extend_from_slice(&esv);
                v.extend_from_slice(&crypto::integrity_pack_header(
                    self.options.asset_id,
                    sequence,
                ));
                v.extend_from_slice(&mic);
                put_klv(&mut packet, &ul::ENCRYPTED_TRIPLET, &v);
            }
        }
        if matches!(self.essence, Essence::Sound(_)) {
            let unit = packet.len() as u64;
            if *self.sound_unit.get_or_insert(unit) != unit {
                return Err(Error::Invalid(
                    "sound edit units must all be the same size".into(),
                ));
            }
        }
        self.file.write_all(&packet)?;
        self.offsets.push(self.stream_pos);
        self.stream_pos += packet.len() as u64;
        Ok(())
    }

    pub fn frames_written(&self) -> u64 {
        self.offsets.len() as u64
    }

    /// Writes the footer, index and RIP, then the final header. Returns the file summary.
    pub fn finish(mut self) -> Result<Summary> {
        let duration = self.offsets.len() as u64;
        if duration == 0 {
            return Err(Error::Invalid("no frames were written".into()));
        }
        let containers = self.containers();
        let footer_pos = HEADER_SIZE + PARTITION_PACK_LEN as u64 + self.stream_pos;

        let index = self.index_segments();
        let footer = partition_pack(
            &ul::FOOTER_COMPLETE,
            footer_pos,
            HEADER_SIZE,
            footer_pos,
            0,
            index.len() as u64,
            INDEX_SID,
            0,
            &containers,
        );
        self.file.write_all(&footer)?;
        self.file.write_all(&index)?;

        let rip = Bytes::default()
            .u32(0)
            .u64(0)
            .u32(BODY_SID)
            .u64(HEADER_SIZE)
            .u32(0)
            .u64(footer_pos)
            .u32(16 + BER_LEN as u32 + 40) // total RIP length, including this field
            .0;
        let mut rip_klv = Vec::new();
        put_klv(&mut rip_klv, &ul::RIP, &rip);
        self.file.write_all(&rip_klv)?;

        // Header partition: pack + metadata, padded with a fill item to exactly 16 KiB.
        let info = HeaderInfo {
            asset_id: self.options.asset_id,
            edit_rate: (self.edit_rate().fps(), 1),
            duration,
            created: self.options.created,
            company: &self.options.company,
            product: &self.options.product,
            version: &self.options.version,
            product_uid: PRODUCT_UID,
            descriptor: self.descriptor_info(),
            encryption: self.crypt.as_ref().map(|c| EncryptionInfo {
                context_id: c.context_id,
                key_id: c.key.id,
            }),
        };
        let meta = metadata::build(&info, self.options.ids.as_ref());
        let header_byte_count = HEADER_SIZE - PARTITION_PACK_LEN as u64;
        let fill_len = header_byte_count as usize - meta.len();
        if fill_len < 16 + BER_LEN {
            return Err(Error::HeaderTooLarge(meta.len()));
        }
        let mut header = partition_pack(
            &ul::HEADER_CLOSED_COMPLETE,
            0,
            0,
            footer_pos,
            header_byte_count,
            0,
            0,
            0,
            &containers,
        );
        header.extend_from_slice(&meta);
        put_klv(&mut header, &ul::FILL, &vec![0u8; fill_len - 16 - BER_LEN]);
        debug_assert_eq!(header.len() as u64, HEADER_SIZE);

        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header)?;
        self.file.flush()?;
        let size = self.file.get_ref().metadata()?.len();
        Ok(Summary {
            path: self.path,
            asset_id: self.options.asset_id,
            duration,
            size,
            key_id: self.crypt.map(|c| c.key.id),
        })
    }

    fn edit_rate(&self) -> FrameRate {
        match &self.essence {
            Essence::Picture(p) => p.edit_rate,
            Essence::Sound(s) => s.edit_rate,
        }
    }

    fn descriptor_info(&self) -> DescriptorInfo {
        match &self.essence {
            Essence::Picture(_) => {
                DescriptorInfo::Picture(self.j2k.clone().expect("checked in finish"))
            }
            Essence::Sound(s) => DescriptorInfo::Sound {
                sample_rate: s.sample_rate,
                channels: s.channels,
                bits: 24,
                channel_assignment: if s.mca.is_some() {
                    Some(ul::CHANNELS_WILD_TRACK)
                } else {
                    s.channel_assignment
                },
                mca: s.mca.clone(),
            },
        }
    }

    fn containers(&self) -> [Ul; 2] {
        let encrypted = self.crypt.is_some();
        match &self.essence {
            Essence::Picture(_) => [
                ul::GC_MULTIPLE,
                if encrypted {
                    ul::GC_ENCRYPTED
                } else {
                    ul::GC_JPEG2000
                },
            ],
            Essence::Sound(_) if encrypted => [ul::GC_MULTIPLE, ul::GC_ENCRYPTED],
            Essence::Sound(_) => [ul::GC_WAVE, ul::GC_MULTIPLE],
        }
    }

    /// Index table: constant bytes per edit unit for sound, one entry per frame for pictures.
    fn index_segments(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut primer = Primer::default(); // tags here are all static; the primer isn't written
        let rate = rational(self.edit_rate().fps(), 1);
        if let Some(unit) = self.sound_unit {
            let mut s = LocalSet::new(ul::INDEX_SEGMENT, self.options.ids.new_uuid(), &mut primer);
            s.prop(&mut primer, p::INDEX_EDIT_RATE, &rate)
                .prop(&mut primer, p::INDEX_START, &u64v(0))
                .prop(
                    &mut primer,
                    p::INDEX_DURATION,
                    &u64v(self.offsets.len() as u64),
                )
                .prop(&mut primer, p::EDIT_UNIT_BYTE_COUNT, &u32v(unit as u32))
                .prop(&mut primer, p::INDEX_SID, &u32v(INDEX_SID))
                .prop(&mut primer, p::BODY_SID, &u32v(BODY_SID))
                .prop(&mut primer, p::SLICE_COUNT, &u8v(0))
                .prop(&mut primer, p::POS_TABLE_COUNT, &u8v(0))
                .prop(&mut primer, p::INDEX_ENTRIES, &batch::<[u8; 0]>(&[], 11));
            s.finish(&mut out);
            return out;
        }
        for (n, chunk) in self.offsets.chunks(ENTRIES_PER_SEGMENT).enumerate() {
            let entries: Vec<[u8; 11]> = chunk
                .iter()
                .map(|&off| {
                    let mut e = [0u8; 11];
                    e[2] = 0x80; // random access point
                    e[3..].copy_from_slice(&off.to_be_bytes());
                    e
                })
                .collect();
            let mut s = LocalSet::new(ul::INDEX_SEGMENT, self.options.ids.new_uuid(), &mut primer);
            s.prop(&mut primer, p::INDEX_EDIT_RATE, &rate)
                .prop(
                    &mut primer,
                    p::INDEX_START,
                    &u64v((n * ENTRIES_PER_SEGMENT) as u64),
                )
                .prop(&mut primer, p::INDEX_DURATION, &u64v(chunk.len() as u64))
                .prop(&mut primer, p::EDIT_UNIT_BYTE_COUNT, &u32v(0))
                .prop(&mut primer, p::INDEX_SID, &u32v(INDEX_SID))
                .prop(&mut primer, p::BODY_SID, &u32v(BODY_SID))
                .prop(&mut primer, p::SLICE_COUNT, &u8v(0))
                .prop(&mut primer, p::POS_TABLE_COUNT, &u8v(0))
                .prop(&mut primer, p::DELTA_ENTRIES, &batch(&[[0u8; 6]], 6))
                .prop(&mut primer, p::INDEX_ENTRIES, &batch(&entries, 11));
            s.finish(&mut out);
        }
        out
    }
}

/// KDCP's product UID in the Identification set (constant across versions).
const PRODUCT_UID: Uuid = Uuid::from_u128(0x4b444350_6b64_4370_8b65_74636f6d0001);

#[allow(clippy::too_many_arguments)]
fn partition_pack(
    key: &Ul,
    this: u64,
    previous: u64,
    footer: u64,
    header_bytes: u64,
    index_bytes: u64,
    index_sid: u32,
    body_sid: u32,
    containers: &[Ul; 2],
) -> Vec<u8> {
    let value = Bytes::default()
        .u16(1) // major version
        .u16(2) // minor version
        .u32(1) // KAG size
        .u64(this)
        .u64(previous)
        .u64(footer)
        .u64(header_bytes)
        .u64(index_bytes)
        .u32(index_sid)
        .u64(0) // body offset
        .u32(body_sid)
        .raw(&ul::OP_ATOM)
        .raw(&batch(containers, 16))
        .0;
    let mut out = Vec::with_capacity(PARTITION_PACK_LEN);
    put_klv(&mut out, key, &value);
    debug_assert_eq!(out.len(), PARTITION_PACK_LEN);
    out
}
