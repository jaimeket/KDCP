//! DCPs to edit (plan Phase 12, E0): any mix of standard, size, reels, sound layout, subtitles,
//! 3D and encryption, built straight from synthetic essence, plus a version file over one.

use std::path::{Path, PathBuf};

use kdcp_core::{FrameRate, RandomIds, Timestamp, Uuid};
use kdcp_crypto::Signer;
use kdcp_dcp::cpl::{
    CompositionMetadata, ContentKind, Cpl, Marker, PictureAsset, Reel, ReelAsset, ReelMarkers,
};
use kdcp_dcp::{PackageOptions, Standard, TrackFileEntry, write_package};
use kdcp_j2k::{J2kParams, Quality, Xyz12Image};
use kdcp_mxf::mca::{Mca, Soundfield};
use kdcp_mxf::{ContentKey, Essence, PictureInfo, SoundInfo, TrackFileWriter, WriterOptions};
use rayon::prelude::*;

/// A DCP to build with [`build_fixture`].
#[derive(Clone)]
pub struct Fixture {
    pub standard: Standard,
    pub size: (u32, u32),
    /// Frames of each reel.
    pub reels: Vec<u64>,
    /// 6 (5.1) or 16 (7.1 with HI and VI).
    pub channels: u32,
    /// Subtitles in composition frames (first, end, text), split over the reels.
    pub subtitles: Vec<(u64, u64, &'static str)>,
    pub stereo: bool,
    pub encrypted: bool,
}

impl Default for Fixture {
    fn default() -> Self {
        Fixture {
            standard: Standard::Smpte,
            size: (1998, 1080),
            reels: vec![48],
            channels: 6,
            subtitles: Vec::new(),
            stereo: false,
            encrypted: false,
        }
    }
}

pub struct BuiltFixture {
    pub dir: PathBuf,
    pub cpl: Cpl,
    /// (KDM key type, key).
    pub keys: Vec<(&'static str, ContentKey)>,
}

pub const TITLE: &str = "FIXTURE_TST-1_F_EN-XX_US-NR_51_2K_KET_20261210_KET_SMPTE_OV";

/// The picture of frame `n`: gradients and a moving bar, different in every frame and eye.
pub fn fixture_frame(size: (u32, u32), n: u64, right: bool) -> Xyz12Image {
    let (w, h) = size;
    let mut img = Xyz12Image::new(w, h);
    let bar = (n as u32 * 37 + 100) % w;
    let shift = u32::from(right) * 24;
    for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let v = if (x + shift).abs_diff(bar) < w / 40 {
            3200
        } else {
            (x * 2000 / w + 500) as u16
        };
        *px = [v, (y * 2000 / h + 500) as u16, 1500 + (n % 64) as u16 * 4];
    }
    img
}

/// 24-bit PCM of frame `n`: a different ramp in every channel, so any slip shows.
fn sound_block(n: u64, channels: u32) -> Vec<u8> {
    let mut block = Vec::with_capacity(2000 * channels as usize * 3);
    for s in 0..2000 {
        let t = n * 2000 + s;
        for c in 0..channels as u64 {
            let v = ((t * (c + 1) * 97) % 400_000) as i32 - 200_000;
            block.extend_from_slice(&v.to_le_bytes()[..3]);
        }
    }
    block
}

pub fn build_fixture(dir: &Path, f: &Fixture, signer: &Signer) -> anyhow::Result<BuiltFixture> {
    std::fs::create_dir_all(dir)?;
    let fps = FrameRate::FPS_24;
    let interop = f.standard == Standard::Interop;
    let key = |kind| (kind, ContentKey::generate());
    let mut keys = Vec::new();
    if f.encrypted {
        keys.extend([key("MDIK"), key("MDAK")]);
        if !f.subtitles.is_empty() && !interop {
            keys.push(key("MDSK"));
        }
    }
    let find = |kind: &str| keys.iter().find(|k| k.0 == kind).map(|k| k.1.clone());
    let options = |id, key: Option<ContentKey>, stereo| WriterOptions {
        asset_id: id,
        key,
        interop,
        stereo,
        ..WriterOptions::default()
    };
    let params = if f.size.0 > 2048 {
        J2kParams::cinema_4k(100, fps)
    } else {
        J2kParams::cinema_2k(100, fps)
    }
    .with_quality(Quality::Standard);
    let encoder = kdcp_j2k::default_encoder();

    let mca = if f.channels > 6 {
        Mca::standard(Soundfield::SevenOneDs, f.channels as usize, "en")
    } else {
        Mca::standard(Soundfield::FiveOne, 6, "en")
    };
    let total: u64 = f.reels.iter().sum();
    let mut tracks = Vec::new();
    let mut reels = Vec::new();
    let mut start = 0;
    for (ri, &len) in f.reels.iter().enumerate() {
        let asset = |id, kind: &str| ReelAsset {
            id,
            annotation: None,
            edit_rate: (24, 1),
            intrinsic_duration: len,
            entry_point: 0,
            duration: len,
            key_id: find(kind).map(|k| k.id),
            hash: None,
        };
        let mut add = |id, name: &str| {
            tracks.push(TrackFileEntry {
                id,
                file_name: name.to_string(),
            })
        };

        let pic = Uuid::new_v4();
        let name = format!("j2c_{pic}.mxf");
        let mut w = TrackFileWriter::create(
            &dir.join(&name),
            Essence::Picture(PictureInfo { edit_rate: fps }),
            options(pic, find("MDIK"), f.stereo),
        )?;
        let frames: Vec<Vec<Vec<u8>>> = (start..start + len)
            .into_par_iter()
            .map(|n| {
                (0..=u8::from(f.stereo))
                    .map(|eye| encoder.encode(&fixture_frame(f.size, n, eye == 1), &params))
                    .collect::<Result<_, _>>()
            })
            .collect::<Result<_, _>>()?;
        for eye in frames.iter().flatten() {
            w.write_frame(eye)?;
        }
        w.finish()?;
        add(pic, &name);

        let snd = Uuid::new_v4();
        let name = format!("pcm_{snd}.mxf");
        let mut w = TrackFileWriter::create(
            &dir.join(&name),
            Essence::Sound(SoundInfo {
                edit_rate: fps,
                sample_rate: 48_000,
                channels: f.channels,
                channel_assignment: None,
                mca: (!interop).then(|| mca.clone().into()),
            }),
            options(snd, find("MDAK"), false),
        )?;
        for n in start..start + len {
            w.write_frame(&sound_block(n, f.channels))?;
        }
        w.finish()?;
        add(snd, &name);

        let subtitle = if f.subtitles.is_empty() {
            None
        } else {
            let (id, files) = write_subtitles(dir, f, ri, start, len, find("MDSK"))?;
            for (id, name) in files {
                add(id, &name);
            }
            Some(asset(id, "MDSK"))
        };

        let mut markers = Vec::new();
        if ri == 0 {
            markers.push(("FFOC", 1));
        }
        if ri == f.reels.len() - 1 {
            markers.push(("LFOC", len - 1));
        }
        reels.push(Reel {
            id: Uuid::new_v4(),
            picture: Some(PictureAsset {
                asset: asset(pic, "MDIK"),
                frame_rate: (24, 1),
                screen_aspect: f.size,
                stereo: f.stereo,
            }),
            sound: Some(asset(snd, "MDAK")),
            subtitle_language: subtitle.as_ref().map(|_| "fr".into()),
            subtitle,
            immersive: None,
            markers: (!markers.is_empty()).then(|| ReelMarkers {
                id: Uuid::new_v4(),
                markers: markers
                    .into_iter()
                    .map(|(l, offset)| Marker {
                        label: l.into(),
                        offset,
                    })
                    .collect(),
            }),
        });
        start += len;
    }
    debug_assert_eq!(start, total);

    let now = Timestamp::now();
    let mut title = TITLE.to_string();
    if f.size.0 > 2048 {
        title = title.replace("_2K_", "_4K_");
    }
    if !f.subtitles.is_empty() {
        title = title.replace("_EN-XX_", "_EN-FR_");
    }
    if f.stereo {
        title = title
            .replace("TST-1", "TST-1-3D")
            .replace("SMPTE", "SMPTE-3D");
    }
    if interop {
        title = title.replace("SMPTE", "IOP");
    }
    let mut cpl = Cpl {
        id: Uuid::new_v4(),
        annotation: Some(title.clone()),
        issue_date: now,
        issuer: "KDCP test".into(),
        creator: "KDCP test".into(),
        content_title: title.clone(),
        content_kind: ContentKind::Test,
        content_version_id: format!("urn:uuid:{}", Uuid::new_v4()),
        content_version_label: "1".into(),
        ratings: vec![],
        reels,
        metadata: (!interop).then(|| CompositionMetadata {
            id: Uuid::new_v4(),
            full_title: "Fixture".into(),
            title_language: "en".into(),
            release_territory: "US".into(),
            version_number: 1,
            chain: None,
            distributor: None,
            facility: Some("KDCP".into()),
            main_sound_configuration: mca.soundfield.cpl_configuration(&mca.channels),
            main_sound_sample_rate: 48_000,
            stored_area: f.size,
            active_area: f.size,
            subtitle_languages: if f.subtitles.is_empty() {
                vec![]
            } else {
                vec!["fr".into()]
            },
            sign_language: None,
        }),
    };
    package(dir, f.standard, &mut cpl, &tracks, signer)?;
    Ok(BuiltFixture {
        dir: dir.to_path_buf(),
        cpl,
        keys,
    })
}

/// A version file over `ov`: its picture, and new sound (the OV's, with every sample negated).
pub fn build_vf(dir: &Path, ov: &BuiltFixture, signer: &Signer) -> anyhow::Result<Cpl> {
    std::fs::create_dir_all(dir)?;
    let mut cpl = ov.cpl.clone();
    cpl.id = Uuid::new_v4();
    cpl.content_title = cpl.content_title.replace("_OV", "_VF");
    cpl.annotation = Some(cpl.content_title.clone());
    let mut tracks = Vec::new();
    let mut start = 0;
    for r in &mut cpl.reels {
        let len = r.duration();
        let id = Uuid::new_v4();
        let file_name = format!("pcm_{id}.mxf");
        let mut w = TrackFileWriter::create(
            &dir.join(&file_name),
            Essence::Sound(SoundInfo {
                edit_rate: FrameRate::FPS_24,
                sample_rate: 48_000,
                channels: 6,
                channel_assignment: None,
                mca: Some(Mca::standard(Soundfield::FiveOne, 6, "en").into()),
            }),
            WriterOptions {
                asset_id: id,
                ..WriterOptions::default()
            },
        )?;
        for n in start..start + len {
            let inverted: Vec<u8> = sound_block(n, 6).iter().map(|b| !b).collect();
            w.write_frame(&inverted)?;
        }
        w.finish()?;
        if let Some(s) = &mut r.sound {
            s.id = id;
            s.key_id = None;
            s.hash = None;
        }
        tracks.push(TrackFileEntry { id, file_name });
        start += len;
    }
    package(dir, Standard::Smpte, &mut cpl, &tracks, signer)?;
    Ok(cpl)
}

fn package(
    dir: &Path,
    standard: Standard,
    cpl: &mut Cpl,
    tracks: &[TrackFileEntry],
    signer: &Signer,
) -> anyhow::Result<()> {
    let options = PackageOptions {
        standard,
        signer: Some(signer),
        issuer: "KDCP test".into(),
        creator: "KDCP test".into(),
        annotation: cpl.content_title.clone(),
        issue_date: Timestamp::now(),
        ids: &RandomIds,
        annotation_text: true,
    };
    write_package(dir, cpl, tracks, &options, |_| {})?;
    Ok(())
}

type Files = Vec<(Uuid, String)>;

/// One reel's subtitle file(s): (asset id, every file).
fn write_subtitles(
    dir: &Path,
    f: &Fixture,
    reel: usize,
    start: u64,
    len: u64,
    key: Option<ContentKey>,
) -> anyhow::Result<(Uuid, Files)> {
    use kdcp_subs::{InteropOptions, SmpteOptions, Subtitles};
    let mut srt = String::new();
    let stamp = |n: u64| {
        let ms = n * 1000 / 24;
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    for (i, (a, b, text)) in f.subtitles.iter().enumerate() {
        srt += &format!("{}\n{} --> {}\n{text}\n\n", i + 1, stamp(*a), stamp(*b));
    }
    let seconds = |n: u64| n as f64 / 24.0;
    let subs = Subtitles::load_str_srt(&srt).shifted(-seconds(start), seconds(len));
    let id = Uuid::new_v4();
    let font_id = Uuid::new_v4();
    if f.standard == Standard::Interop {
        let folder = dir.join(id.to_string());
        std::fs::create_dir_all(&folder)?;
        let xml = kdcp_subs::write_interop(
            &subs,
            &InteropOptions {
                id,
                movie_title: "Fixture",
                reel_number: reel as u32 + 1,
                language: "French",
                frame_rate: FrameRate::FPS_24,
                font_id: "theFont",
                font_uri: "font.ttf",
                size: 42,
                reel_duration: seconds(len),
            },
        );
        std::fs::write(folder.join("subtitle.xml"), xml)?;
        std::fs::write(folder.join("font.ttf"), kdcp_subs::DEFAULT_FONT)?;
        return Ok((
            id,
            vec![
                (id, format!("{id}/subtitle.xml")),
                (font_id, format!("{id}/font.ttf")),
            ],
        ));
    }
    let doc = Uuid::new_v4();
    let xml = kdcp_subs::write_smpte(
        &subs,
        &SmpteOptions {
            id: doc,
            content_title: "Fixture",
            annotation: None,
            issue_date: Timestamp::now(),
            reel_number: reel as u32 + 1,
            language: "fr",
            frame_rate: FrameRate::FPS_24,
            font_id: "font",
            font_uuid: font_id,
            size: 42,
            reel_duration: seconds(len),
        },
    );
    let name = format!("sub_{id}.mxf");
    let mut w = TrackFileWriter::create(
        &dir.join(&name),
        Essence::TimedText(kdcp_mxf::TimedTextInfo {
            edit_rate: FrameRate::FPS_24,
            duration: len,
            resource_id: doc,
            namespace: kdcp_subs::SMPTE_SUBTITLE_NS.into(),
            language: "fr".into(),
        }),
        WriterOptions {
            asset_id: id,
            key,
            ..WriterOptions::default()
        },
    )?;
    w.write_frame(xml.as_bytes())?;
    w.write_resource(
        font_id,
        "application/x-font-opentype",
        kdcp_subs::DEFAULT_FONT,
    )?;
    w.finish()?;
    Ok((id, vec![(id, name)]))
}
