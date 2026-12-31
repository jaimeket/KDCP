//! Header metadata for an OP-Atom DCP track file: primer + structural sets, in the same order
//! and with the same properties as asdcplib writes them.

use kdcp_core::{IdGen, Timestamp, Uuid};

use crate::klv::{
    self, LocalSet, Primer, Prop, batch, props as p, rational, u8v, u16v, u32v, u64v, umid, utf16,
};
use crate::ul::{self, Ul, dynamic};

/// Everything the header needs, known once all frames are written.
pub struct HeaderInfo<'a> {
    pub asset_id: Uuid,
    pub edit_rate: (u32, u32),
    pub duration: u64,
    pub created: Timestamp,
    pub company: &'a str,
    pub product: &'a str,
    pub version: &'a str,
    pub product_uid: Uuid,
    pub descriptor: DescriptorInfo,
    pub encryption: Option<EncryptionInfo>,
    /// MXF Interop labels (asdcplib's non-SMPTE mode).
    pub interop: bool,
    /// ST 429-10 stereoscopic picture: left and right frames alternate.
    pub stereo: bool,
}

pub struct EncryptionInfo {
    pub context_id: Uuid,
    pub key_id: Uuid,
}

/// An ancillary resource (a font) of a timed-text file, stored in its own generic stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceInfo {
    pub id: Uuid,
    pub mime_type: String,
    /// The generic stream's BodySID.
    pub stream_id: u32,
}

pub enum DescriptorInfo {
    Picture(J2kHeader),
    /// ST 429-5 timed text: the XML document's Id, namespace and language, and its fonts.
    TimedText {
        resource_id: Uuid,
        namespace: String,
        language: String,
        resources: Vec<ResourceInfo>,
    },
    Immersive(crate::ImmersiveInfo),
    Sound {
        sample_rate: u32,
        channels: u32,
        bits: u32,
        channel_assignment: Option<Ul>,
        mca: Option<crate::mca::McaLabels>,
    },
}

/// JPEG2000 main-header fields copied from the first codestream (ST 422 sub-descriptor).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct J2kHeader {
    pub rsiz: u16,
    pub width: u32,
    pub height: u32,
    pub x_offset: u32,
    pub y_offset: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub tile_x_offset: u32,
    pub tile_y_offset: u32,
    /// Per component: (Ssiz, XRsiz, YRsiz).
    pub components: Vec<[u8; 3]>,
    /// COD marker body after Lcod (Scod, SGcod, SPcod).
    pub coding_style: Vec<u8>,
    /// QCD marker body after Lqcd (Sqcd, SPqcd).
    pub quantization: Vec<u8>,
}

impl J2kHeader {
    /// Extracts the fields from a codestream's main header.
    pub fn parse(cs: &[u8]) -> Option<J2kHeader> {
        let u16_at = |i: usize| cs.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        let u32_at = |i: usize| {
            cs.get(i..i + 4)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        };
        if u16_at(0)? != 0xff4f {
            return None;
        }
        let (mut siz, mut cod, mut qcd) = (None, None, None);
        let mut pos = 2;
        while let Some(marker) = u16_at(pos) {
            if marker == 0xff90 {
                break;
            }
            let len = u16_at(pos + 2)? as usize;
            let body = cs.get(pos + 4..pos + 2 + len)?;
            match marker {
                0xff51 => siz = Some(pos + 4),
                0xff52 => cod = Some(body.to_vec()),
                0xff5c => qcd = Some(body.to_vec()),
                _ => {}
            }
            pos += 2 + len;
        }
        let s = siz?;
        let csiz = u16_at(s + 34)? as usize;
        let components = (0..csiz)
            .map(|i| {
                cs.get(s + 36 + i * 3..s + 39 + i * 3)
                    .map(|b| [b[0], b[1], b[2]])
            })
            .collect::<Option<Vec<_>>>()?;
        Some(J2kHeader {
            rsiz: u16_at(s)?,
            width: u32_at(s + 2)?,
            height: u32_at(s + 6)?,
            x_offset: u32_at(s + 10)?,
            y_offset: u32_at(s + 14)?,
            tile_width: u32_at(s + 18)?,
            tile_height: u32_at(s + 22)?,
            tile_x_offset: u32_at(s + 26)?,
            tile_y_offset: u32_at(s + 30)?,
            components,
            coding_style: cod?,
            quantization: qcd?,
        })
    }
}

/// Track number = last four bytes of the essence element key.
pub fn track_number(essence_key: &Ul) -> u32 {
    u32::from_be_bytes([
        essence_key[12],
        essence_key[13],
        essence_key[14],
        essence_key[15],
    ])
}

/// `(essence container UL, data definition, essence key, package name, track name)`.
fn essence_kind(d: &DescriptorInfo, stereo: bool) -> (Ul, Ul, Ul, &'static str, &'static str) {
    match d {
        DescriptorInfo::Picture(_) if stereo => (
            ul::GC_JPEG2000,
            ul::DATA_DEF_PICTURE,
            ul::ESSENCE_J2K,
            "File Package: SMPTE 429-10 frame wrapping of stereoscopic JPEG 2000 codestreams",
            "Picture Track",
        ),
        DescriptorInfo::Picture(_) => (
            ul::GC_JPEG2000,
            ul::DATA_DEF_PICTURE,
            ul::ESSENCE_J2K,
            "File Package: SMPTE 429-4 frame wrapping of JPEG 2000 codestreams",
            "Picture Track",
        ),
        DescriptorInfo::Sound { .. } => (
            ul::GC_WAVE,
            ul::DATA_DEF_SOUND,
            ul::ESSENCE_WAVE,
            "File Package: SMPTE 382M frame wrapping of wave audio",
            "Sound Track",
        ),
        DescriptorInfo::TimedText { .. } => (
            ul::GC_TIMED_TEXT,
            ul::DATA_DEF_TIMED_TEXT,
            ul::ESSENCE_TIMED_TEXT,
            "File Package: SMPTE 429-5 clip wrapping of D-Cinema Timed Text data",
            "Timed Text Track",
        ),
        DescriptorInfo::Immersive(_) => (
            ul::GC_IMMERSIVE,
            ul::DATA_DEF_TIMED_TEXT, // the generic "data" definition
            ul::ESSENCE_IMMERSIVE,
            "File Package: SMPTE 429-18 frame wrapping of immersive audio data",
            "Immersive Audio Track",
        ),
    }
}

/// Essence container labels listed in partition packs and the preface.
pub fn partition_containers(info: &HeaderInfo) -> [Ul; 2] {
    let (container, ..) = essence_kind(&info.descriptor, info.stereo);
    let specific = if info.encryption.is_some() {
        ul::GC_ENCRYPTED
    } else {
        container
    };
    // asdcplib lists the generic "multiple" label alongside the specific one.
    match info.descriptor {
        DescriptorInfo::Picture(_)
        | DescriptorInfo::TimedText { .. }
        | DescriptorInfo::Immersive(_) => [ul::GC_MULTIPLE, specific],
        DescriptorInfo::Sound { .. } if info.encryption.is_some() => [ul::GC_MULTIPLE, specific],
        DescriptorInfo::Sound { .. } => [specific, ul::GC_MULTIPLE],
    }
}

/// Builds the primer pack and all header metadata sets.
pub fn build(info: &HeaderInfo, ids: &dyn IdGen) -> Vec<u8> {
    let mut primer = Primer::default();
    let mut sets: Vec<u8> = Vec::new();
    let id = || ids.new_uuid();
    let refs = |ids: &[Uuid]| batch(&ids.iter().map(|u| *u.as_bytes()).collect::<Vec<_>>(), 16);
    let ts = klv::timestamp(info.created);
    let edit_rate = rational(info.edit_rate.0, info.edit_rate.1);
    // Stereoscopic files count eye frames in the timecode base and the descriptor's rate.
    let eye_rate = if info.stereo {
        rational(info.edit_rate.0 * 2, info.edit_rate.1)
    } else {
        edit_rate.clone()
    };
    let tc_rate = if info.stereo {
        (info.edit_rate.0 * 2, info.edit_rate.1)
    } else {
        info.edit_rate
    };
    let duration = u64v(info.duration);
    let (container, data_def, essence_key, package_name, track_name) =
        essence_kind(&info.descriptor, info.stereo);

    let sub_descriptors_ul = if info.interop {
        dynamic::SUB_DESCRIPTORS_INTEROP
    } else {
        dynamic::SUB_DESCRIPTORS
    };
    let preface_id = id();
    let ident_id = id();
    let storage_id = id();
    let ecd_id = id();
    let material_id = id();
    let source_id = id();
    let material_umid = umid(id());
    let source_umid = umid(info.asset_id);
    let descriptor_id = id();
    let subdescriptor_id = id();

    // Preface
    let mut s = LocalSet::new(ul::PREFACE, preface_id, &mut primer);
    s.prop(&mut primer, p::LAST_MODIFIED, &ts)
        .prop(&mut primer, p::VERSION, &u16v(0x0102))
        .prop(&mut primer, p::OBJECT_MODEL_VERSION, &u32v(1))
        .prop(&mut primer, p::PRIMARY_PACKAGE, source_id.as_bytes())
        .prop(&mut primer, p::IDENTIFICATIONS, &refs(&[ident_id]))
        .prop(&mut primer, p::CONTENT_STORAGE, storage_id.as_bytes())
        .prop(
            &mut primer,
            p::OPERATIONAL_PATTERN,
            if info.interop {
                &ul::OP_ATOM_INTEROP
            } else {
                &ul::OP_ATOM
            },
        )
        .prop(
            &mut primer,
            p::ESSENCE_CONTAINERS,
            &batch(&partition_containers(info), 16),
        );
    let dm: Vec<Ul> = info
        .encryption
        .iter()
        .map(|_| ul::DM_CRYPTO_SCHEME)
        .collect();
    s.prop(&mut primer, p::DM_SCHEMES, &batch(&dm, 16));
    s.finish(&mut sets);

    // Identification
    let mut s = LocalSet::new(ul::IDENTIFICATION, ident_id, &mut primer);
    let version = product_version(info.version);
    s.prop(&mut primer, p::THIS_GENERATION, id().as_bytes())
        .prop(&mut primer, p::COMPANY_NAME, &utf16(info.company))
        .prop(&mut primer, p::PRODUCT_NAME, &utf16(info.product))
        .prop(&mut primer, p::PRODUCT_VERSION, &version)
        .prop(&mut primer, p::VERSION_STRING, &utf16(info.version))
        .prop(&mut primer, p::PRODUCT_UID, info.product_uid.as_bytes())
        .prop(&mut primer, p::MODIFICATION_DATE, &ts)
        .prop(&mut primer, p::TOOLKIT_VERSION, &version)
        .prop(&mut primer, p::PLATFORM, &utf16("unix"));
    s.finish(&mut sets);

    // ContentStorage and EssenceContainerData
    let mut s = LocalSet::new(ul::CONTENT_STORAGE, storage_id, &mut primer);
    s.prop(&mut primer, p::PACKAGES, &refs(&[material_id, source_id]))
        .prop(&mut primer, p::ESSENCE_CONTAINER_DATA, &refs(&[ecd_id]));
    s.finish(&mut sets);
    let mut s = LocalSet::new(ul::ESSENCE_CONTAINER_DATA, ecd_id, &mut primer);
    s.prop(&mut primer, p::LINKED_PACKAGE, &source_umid)
        .prop(&mut primer, p::INDEX_SID, &u32v(129))
        .prop(&mut primer, p::BODY_SID, &u32v(1));
    s.finish(&mut sets);

    // Material package: timecode track + essence track referencing the file package.
    let (mp_tc, mp_ess) = (id(), id());
    package(
        &mut sets,
        &mut primer,
        ul::MATERIAL_PACKAGE,
        material_id,
        &material_umid,
        "Material Package",
        &ts,
        &[mp_tc, mp_ess],
        None,
    );
    timecode_track(
        &mut sets,
        &mut primer,
        mp_tc,
        &edit_rate,
        &duration,
        tc_rate,
        &id,
    );
    essence_track(
        &mut sets,
        &mut primer,
        mp_ess,
        0,
        track_name,
        &edit_rate,
        data_def,
        &duration,
        &source_umid,
        2,
        &id,
    );

    // File (source) package.
    let (fp_tc, fp_ess) = (id(), id());
    let dm_track = info.encryption.as_ref().map(|_| id());
    let tracks: Vec<Uuid> = [Some(fp_tc), Some(fp_ess), dm_track]
        .into_iter()
        .flatten()
        .collect();
    package(
        &mut sets,
        &mut primer,
        ul::SOURCE_PACKAGE,
        source_id,
        &source_umid,
        package_name,
        &ts,
        &tracks,
        Some(descriptor_id),
    );
    timecode_track(
        &mut sets,
        &mut primer,
        fp_tc,
        &edit_rate,
        &duration,
        tc_rate,
        &id,
    );
    essence_track(
        &mut sets,
        &mut primer,
        fp_ess,
        // asdcplib leaves the timed-text track number at 0.
        if matches!(info.descriptor, DescriptorInfo::TimedText { .. }) {
            0
        } else {
            track_number(&essence_key)
        },
        track_name,
        &edit_rate,
        data_def,
        &duration,
        &[0; 32],
        0,
        &id,
    );

    if let (Some(enc), Some(dm_track)) = (&info.encryption, dm_track) {
        let (seq, segment, framework, context) = (id(), id(), id(), id());
        let mut s = LocalSet::new(ul::STATIC_TRACK, dm_track, &mut primer);
        s.prop(&mut primer, p::TRACK_ID, &u32v(3))
            .prop(&mut primer, p::TRACK_NUMBER, &u32v(0))
            .prop(&mut primer, p::TRACK_NAME, &utf16("Descriptive Track"))
            .prop(&mut primer, p::TRACK_SEQUENCE, seq.as_bytes());
        s.finish(&mut sets);
        let mut s = LocalSet::new(ul::SEQUENCE, seq, &mut primer);
        s.prop(&mut primer, p::DATA_DEFINITION, &ul::DATA_DEF_DESCRIPTIVE)
            .prop(&mut primer, p::COMPONENTS, &refs(&[segment]));
        s.finish(&mut sets);
        let mut s = LocalSet::new(ul::DM_SEGMENT, segment, &mut primer);
        s.prop(&mut primer, p::DATA_DEFINITION, &ul::DATA_DEF_DESCRIPTIVE)
            .prop(
                &mut primer,
                p::EVENT_COMMENT,
                &utf16("AS-DCP KLV Encryption"),
            )
            .prop(&mut primer, p::DM_FRAMEWORK, framework.as_bytes());
        s.finish(&mut sets);
        let mut s = LocalSet::new(ul::CRYPTO_FRAMEWORK, framework, &mut primer);
        s.prop(
            &mut primer,
            Prop::Dynamic(dynamic::CRYPTO_CONTEXT_SR),
            context.as_bytes(),
        );
        s.finish(&mut sets);
        let mut s = LocalSet::new(ul::CRYPTO_CONTEXT, context, &mut primer);
        s.prop(
            &mut primer,
            Prop::Dynamic(dynamic::CRYPTO_CONTEXT_ID),
            enc.context_id.as_bytes(),
        )
        .prop(
            &mut primer,
            Prop::Dynamic(dynamic::CRYPTO_SOURCE_CONTAINER),
            &container,
        )
        .prop(
            &mut primer,
            Prop::Dynamic(dynamic::CRYPTO_CIPHER),
            &ul::CIPHER_AES128_CBC,
        )
        .prop(
            &mut primer,
            Prop::Dynamic(dynamic::CRYPTO_MIC),
            &ul::MIC_HMAC_SHA1,
        )
        .prop(
            &mut primer,
            Prop::Dynamic(dynamic::CRYPTO_KEY_ID),
            enc.key_id.as_bytes(),
        );
        s.finish(&mut sets);
    }

    // Essence descriptor
    match &info.descriptor {
        DescriptorInfo::TimedText {
            resource_id,
            namespace,
            language,
            resources,
        } => {
            let d = |u| Prop::Dynamic(u);
            let sub_ids: Vec<Uuid> = resources.iter().map(|_| id()).collect();
            let mut s = LocalSet::new(ul::TIMED_TEXT_DESCRIPTOR, descriptor_id, &mut primer);
            s.prop(&mut primer, d(sub_descriptors_ul), &refs(&sub_ids));
            file_descriptor(&mut s, &mut primer, &edit_rate, &duration, container);
            s.prop(&mut primer, p::DATA_ESSENCE_CODING, &[0u8; 16])
                .prop(
                    &mut primer,
                    d(dynamic::TT_RESOURCE_ID),
                    resource_id.as_bytes(),
                )
                .prop(&mut primer, d(dynamic::TT_UCS_ENCODING), &utf16("UTF-8"))
                .prop(&mut primer, d(dynamic::TT_NAMESPACE), &utf16(namespace))
                .prop(&mut primer, d(dynamic::TT_LANGUAGES), &utf16(language));
            s.finish(&mut sets);
            for (r, sub_id) in resources.iter().zip(sub_ids) {
                let mut s = LocalSet::new(ul::TIMED_TEXT_RESOURCE, sub_id, &mut primer);
                s.prop(&mut primer, d(dynamic::TT_ANCILLARY_ID), r.id.as_bytes())
                    .prop(&mut primer, d(dynamic::TT_MIME_TYPE), &utf16(&r.mime_type))
                    .prop(&mut primer, p::BODY_SID, &u32v(r.stream_id));
                s.finish(&mut sets);
            }
        }
        DescriptorInfo::Immersive(ia) => {
            let d = |u| Prop::Dynamic(u);
            let mut s = LocalSet::new(ul::IMMERSIVE_DESCRIPTOR, descriptor_id, &mut primer);
            s.prop(
                &mut primer,
                d(sub_descriptors_ul),
                &refs(&[subdescriptor_id]),
            );
            file_descriptor(&mut s, &mut primer, &edit_rate, &duration, container);
            s.prop(
                &mut primer,
                p::DATA_ESSENCE_CODING_IA,
                &ul::IMMERSIVE_CODING,
            );
            s.finish(&mut sets);
            let mut s = LocalSet::new(ul::IMMERSIVE_SUBDESCRIPTOR, subdescriptor_id, &mut primer);
            if let Some(v) = ia.id {
                s.prop(&mut primer, d(dynamic::IA_ID), v.as_bytes());
            }
            s.prop(
                &mut primer,
                d(dynamic::IA_FIRST_FRAME),
                &u32v(ia.first_frame),
            );
            if let Some(v) = ia.max_channels {
                s.prop(&mut primer, d(dynamic::IA_MAX_CHANNELS), &u16v(v));
            }
            if let Some(v) = ia.max_objects {
                s.prop(&mut primer, d(dynamic::IA_MAX_OBJECTS), &u16v(v));
            }
            s.prop(&mut primer, d(dynamic::IA_VERSION), &u8v(ia.version));
            if let Some(v) = ia.sample_rate {
                s.prop(&mut primer, d(dynamic::IA_SAMPLE_RATE), &rational(v, 1));
            }
            s.finish(&mut sets);
        }
        DescriptorInfo::Picture(j2k) => {
            let stereo_sub = if info.stereo { id() } else { Uuid::nil() };
            let subs: Vec<Uuid> = if info.stereo {
                vec![subdescriptor_id, stereo_sub]
            } else {
                vec![subdescriptor_id]
            };
            let mut s = LocalSet::new(ul::RGBA_DESCRIPTOR, descriptor_id, &mut primer);
            s.prop(&mut primer, Prop::Dynamic(sub_descriptors_ul), &refs(&subs));
            file_descriptor(&mut s, &mut primer, &eye_rate, &duration, container);
            let coding = if j2k.rsiz == 4 {
                ul::J2K_4K_PROFILE
            } else {
                ul::J2K_2K_PROFILE
            };
            s.prop(&mut primer, p::FRAME_LAYOUT, &u8v(0))
                .prop(&mut primer, p::STORED_WIDTH, &u32v(j2k.width))
                .prop(&mut primer, p::STORED_HEIGHT, &u32v(j2k.height))
                .prop(
                    &mut primer,
                    p::ASPECT_RATIO,
                    &rational(j2k.width, j2k.height),
                )
                .prop(&mut primer, p::PICTURE_CODING, &coding)
                .prop(&mut primer, p::COMPONENT_MAX_REF, &u32v(4095))
                .prop(&mut primer, p::COMPONENT_MIN_REF, &u32v(0))
                .prop(&mut primer, p::PIXEL_LAYOUT, &[0u8; 16]);
            s.finish(&mut sets);

            j2k_subdescriptor(&mut sets, &mut primer, subdescriptor_id, j2k, None);
            if info.stereo {
                LocalSet::new(ul::STEREO_SUBDESCRIPTOR, stereo_sub, &mut primer).finish(&mut sets);
            }
        }
        DescriptorInfo::Sound {
            sample_rate,
            channels,
            bits,
            channel_assignment,
            mca,
        } => {
            let block_align = channels * bits.div_ceil(8);
            // MCA: one set per soundfield group plus one per labelled channel. Each group is
            // (instance id, link id).
            let groups: Vec<(Uuid, Uuid)> = match mca {
                Some(m) => m.soundfields.iter().map(|_| (id(), id())).collect(),
                None => Vec::new(),
            };
            let labelled: Vec<Uuid> = mca
                .iter()
                .flat_map(|m| m.channels.iter())
                .map(|_| id())
                .collect();
            let mut s = LocalSet::new(ul::WAVE_DESCRIPTOR, descriptor_id, &mut primer);
            if mca.is_some() {
                let subs: Vec<Uuid> = groups
                    .iter()
                    .map(|g| g.0)
                    .chain(labelled.iter().copied())
                    .collect();
                s.prop(&mut primer, Prop::Dynamic(sub_descriptors_ul), &refs(&subs));
            }
            file_descriptor(&mut s, &mut primer, &edit_rate, &duration, container);
            s.prop(
                &mut primer,
                p::AUDIO_SAMPLING_RATE,
                &rational(*sample_rate, 1),
            )
            .prop(&mut primer, p::LOCKED, &u8v(0))
            .prop(&mut primer, p::CHANNEL_COUNT, &u32v(*channels))
            .prop(&mut primer, p::QUANTIZATION_BITS, &u32v(*bits))
            .prop(&mut primer, p::BLOCK_ALIGN, &u16v(block_align as u16))
            .prop(&mut primer, p::AVG_BPS, &u32v(block_align * sample_rate));
            if let Some(assignment) = channel_assignment {
                s.prop(&mut primer, p::CHANNEL_ASSIGNMENT, assignment);
            }
            s.finish(&mut sets);

            if let Some(m) = mca {
                mca_sets(&mut sets, &mut primer, m, &groups, &labelled, &[], &id);
            }
        }
    }

    // The header primer also covers the index table segments in the footer.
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
    if matches!(
        info.descriptor,
        DescriptorInfo::Picture(_)
            | DescriptorInfo::TimedText { .. }
            | DescriptorInfo::Immersive(_)
    ) {
        primer.tag(p::DELTA_ENTRIES);
    }

    let mut out = primer.to_klv();
    out.extend_from_slice(&sets);
    out
}

fn file_descriptor(
    s: &mut LocalSet,
    primer: &mut Primer,
    edit_rate: &[u8],
    duration: &[u8],
    container: Ul,
) {
    s.prop(primer, p::LINKED_TRACK_ID, &u32v(2))
        .prop(primer, p::SAMPLE_RATE, edit_rate)
        .prop(primer, p::CONTAINER_DURATION, duration)
        .prop(primer, p::ESSENCE_CONTAINER, &container);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn package(
    sets: &mut Vec<u8>,
    primer: &mut Primer,
    key: Ul,
    instance: Uuid,
    umid: &[u8; 32],
    name: &str,
    ts: &[u8],
    tracks: &[Uuid],
    descriptor: Option<Uuid>,
) {
    let mut s = LocalSet::new(key, instance, primer);
    let track_refs = batch(
        &tracks.iter().map(|u| *u.as_bytes()).collect::<Vec<_>>(),
        16,
    );
    s.prop(primer, p::PACKAGE_UID, umid)
        .prop(primer, p::PACKAGE_NAME, &utf16(name))
        .prop(primer, p::PACKAGE_CREATED, ts)
        .prop(primer, p::PACKAGE_MODIFIED, ts)
        .prop(primer, p::TRACKS, &track_refs);
    if let Some(d) = descriptor {
        s.prop(primer, p::DESCRIPTOR, d.as_bytes());
    }
    s.finish(sets);
}

pub(crate) fn track_set(
    sets: &mut Vec<u8>,
    primer: &mut Primer,
    instance: Uuid,
    track_id: u32,
    number: u32,
    name: &str,
    seq: Uuid,
    edit_rate: &[u8],
) {
    let mut s = LocalSet::new(ul::TRACK, instance, primer);
    s.prop(primer, p::TRACK_ID, &u32v(track_id))
        .prop(primer, p::TRACK_NUMBER, &u32v(number))
        .prop(primer, p::TRACK_NAME, &utf16(name))
        .prop(primer, p::TRACK_SEQUENCE, seq.as_bytes())
        .prop(primer, p::EDIT_RATE, edit_rate)
        .prop(primer, p::ORIGIN, &u64v(0));
    s.finish(sets);
}

pub(crate) fn sequence(
    sets: &mut Vec<u8>,
    primer: &mut Primer,
    instance: Uuid,
    data_def: Ul,
    duration: &[u8],
    component: Uuid,
) {
    let mut s = LocalSet::new(ul::SEQUENCE, instance, primer);
    s.prop(primer, p::DATA_DEFINITION, &data_def)
        .prop(primer, p::DURATION, duration)
        .prop(primer, p::COMPONENTS, &batch(&[*component.as_bytes()], 16));
    s.finish(sets);
}

fn timecode_track(
    sets: &mut Vec<u8>,
    primer: &mut Primer,
    track: Uuid,
    edit_rate: &[u8],
    duration: &[u8],
    rate: (u32, u32),
    id: &dyn Fn() -> Uuid,
) {
    let (seq, tc) = (id(), id());
    track_set(sets, primer, track, 1, 0, "Timecode Track", seq, edit_rate);
    sequence(sets, primer, seq, ul::DATA_DEF_TIMECODE, duration, tc);
    let mut s = LocalSet::new(ul::TIMECODE_COMPONENT, tc, primer);
    let base = rate.0.div_ceil(rate.1.max(1)) as u16;
    s.prop(primer, p::DATA_DEFINITION, &ul::DATA_DEF_TIMECODE)
        .prop(primer, p::DURATION, duration)
        .prop(primer, p::ROUNDED_TC_BASE, &u16v(base))
        .prop(primer, p::START_TIMECODE, &u64v(0))
        .prop(primer, p::DROP_FRAME, &u8v(0));
    s.finish(sets);
}

#[allow(clippy::too_many_arguments)]
fn essence_track(
    sets: &mut Vec<u8>,
    primer: &mut Primer,
    track: Uuid,
    number: u32,
    name: &str,
    edit_rate: &[u8],
    data_def: Ul,
    duration: &[u8],
    source_umid: &[u8; 32],
    source_track: u32,
    id: &dyn Fn() -> Uuid,
) {
    let (seq, clip) = (id(), id());
    track_set(sets, primer, track, 2, number, name, seq, edit_rate);
    sequence(sets, primer, seq, data_def, duration, clip);
    let mut s = LocalSet::new(ul::SOURCE_CLIP, clip, primer);
    s.prop(primer, p::DATA_DEFINITION, &data_def)
        .prop(primer, p::DURATION, duration)
        .prop(primer, p::START_POSITION, &u64v(0))
        .prop(primer, p::SOURCE_PACKAGE_ID, source_umid)
        .prop(primer, p::SOURCE_TRACK_ID, &u32v(source_track));
    s.finish(sets);
}

/// `"1.2.3"` → MXF ProductVersion (major, minor, patch, build, release as five u16).
pub(crate) fn product_version(v: &str) -> Vec<u8> {
    let mut parts = v.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let mut out = Vec::with_capacity(10);
    for _ in 0..3 {
        out.extend_from_slice(&parts.next().unwrap_or(0).to_be_bytes());
    }
    out.extend_from_slice(&[0, 0, 0, 1]); // build 0, release "released"
    out
}
/// The properties every MCA label set starts with.
pub(crate) fn mca_label(
    s: &mut LocalSet,
    primer: &mut Primer,
    label: &crate::mca::McaLabel,
    link: &Uuid,
) {
    let d = Prop::Dynamic;
    s.prop(
        primer,
        d(dynamic::MCA_LABEL_DICTIONARY_ID),
        &label.dictionary_id,
    )
    .prop(primer, d(dynamic::MCA_LINK_ID), link.as_bytes())
    .prop(primer, d(dynamic::MCA_TAG_SYMBOL), &utf16(&label.symbol))
    .prop(primer, d(dynamic::MCA_TAG_NAME), &utf16(&label.name));
}

/// The JPEG2000 picture sub-descriptor (ST 422), with a `J2CLayout` for IMF.
pub(crate) fn j2k_subdescriptor(
    sets: &mut Vec<u8>,
    primer: &mut Primer,
    instance: Uuid,
    j2k: &J2kHeader,
    layout: Option<&[u8; 16]>,
) {
    let mut s = LocalSet::new(ul::J2K_SUBDESCRIPTOR, instance, primer);
    let d = |u| Prop::Dynamic(u);
    s.prop(primer, d(dynamic::J2K_RSIZE), &u16v(j2k.rsiz))
        .prop(primer, d(dynamic::J2K_XSIZE), &u32v(j2k.width))
        .prop(primer, d(dynamic::J2K_YSIZE), &u32v(j2k.height))
        .prop(primer, d(dynamic::J2K_XOSIZE), &u32v(j2k.x_offset))
        .prop(primer, d(dynamic::J2K_YOSIZE), &u32v(j2k.y_offset))
        .prop(primer, d(dynamic::J2K_XTSIZE), &u32v(j2k.tile_width))
        .prop(primer, d(dynamic::J2K_YTSIZE), &u32v(j2k.tile_height))
        .prop(primer, d(dynamic::J2K_XTOSIZE), &u32v(j2k.tile_x_offset))
        .prop(primer, d(dynamic::J2K_YTOSIZE), &u32v(j2k.tile_y_offset))
        .prop(
            primer,
            d(dynamic::J2K_CSIZE),
            &u16v(j2k.components.len() as u16),
        )
        .prop(
            primer,
            d(dynamic::J2K_COMPONENT_SIZING),
            &batch(&j2k.components, 3),
        )
        .prop(primer, d(dynamic::J2K_CODING_STYLE), &j2k.coding_style)
        .prop(primer, d(dynamic::J2K_QUANTIZATION), &j2k.quantization);
    if let Some(l) = layout {
        s.prop(primer, d(dynamic::J2C_LAYOUT), l);
    }
    s.finish(sets);
}

/// The MCA label sets: one per soundfield group (with `extra` text properties), one per channel.
pub(crate) fn mca_sets(
    sets: &mut Vec<u8>,
    primer: &mut Primer,
    m: &crate::mca::McaLabels,
    groups: &[(Uuid, Uuid)],
    labelled: &[Uuid],
    extra: &[(Ul, &str)],
    id: &dyn Fn() -> Uuid,
) {
    let d = Prop::Dynamic;
    for (label, (instance, link)) in m.soundfields.iter().zip(groups) {
        let mut s = LocalSet::new(ul::SOUNDFIELD_GROUP_LABEL, *instance, primer);
        mca_label(&mut s, primer, label, link);
        if let Some(l) = &label.language {
            s.prop(primer, d(dynamic::RFC5646_SPOKEN_LANGUAGE), l.as_bytes());
        }
        for (property, value) in extra {
            s.prop(primer, d(*property), &utf16(value));
        }
        s.finish(sets);
    }
    for ((channel, label, group), instance) in m.channels.iter().zip(labelled) {
        let mut s = LocalSet::new(ul::AUDIO_CHANNEL_LABEL, *instance, primer);
        mca_label(&mut s, primer, label, &id());
        s.prop(primer, d(dynamic::MCA_CHANNEL_ID), &u32v(*channel));
        if let Some(l) = &label.language {
            s.prop(primer, d(dynamic::RFC5646_SPOKEN_LANGUAGE), l.as_bytes());
        }
        if let Some((_, link)) = group.and_then(|g| groups.get(g)) {
            s.prop(
                primer,
                d(dynamic::SOUNDFIELD_GROUP_LINK_ID),
                link.as_bytes(),
            );
        }
        s.finish(sets);
    }
}
