//! Builds small but complete test DCPs straight from synthetic essence, for verifier and
//! oracle tests (no project model or pipeline needed).

use std::path::Path;

use kdcp_core::{FrameRate, RandomIds, Timestamp, Uuid};
use kdcp_crypto::Signer;
use kdcp_dcp::cpl::{
    CompositionMetadata, ContentKind, Cpl, Marker, PictureAsset, Reel, ReelAsset, ReelMarkers,
};
use kdcp_dcp::{PackageOptions, PackageResult, Standard, TrackFileEntry, write_package};
use kdcp_j2k::{J2kEncoder, J2kParams, Xyz12Image};
use kdcp_mxf::mca::{Mca, Soundfield};
use kdcp_mxf::{ContentKey, Essence, PictureInfo, SoundInfo, TrackFileWriter, WriterOptions};
use rayon::prelude::*;

pub struct TestDcp<'a> {
    /// JPEG2000 encoder to use (OpenJPEG or our native encoder).
    pub encoder: &'a dyn J2kEncoder,
    pub frames: u32,
    pub encrypt: bool,
    pub signer: Option<&'a Signer>,
    pub title: String,
}

pub struct BuiltDcp {
    pub package: PackageResult,
    pub cpl_id: Uuid,
    /// Content keys by key id (for KDM tests).
    pub keys: Vec<ContentKey>,
}

/// A 2K Flat (1998×1080) 24 fps, 5.1, one-reel SMPTE DCP in `dir`.
pub fn build_test_dcp(dir: &Path, spec: &TestDcp) -> anyhow::Result<BuiltDcp> {
    build_test_dcp_as(dir, spec, Standard::Smpte)
}

/// The same DCP in either standard (Interop: MXF Interop labels, no MCA, Interop XML).
pub fn build_test_dcp_as(
    dir: &Path,
    spec: &TestDcp,
    standard: Standard,
) -> anyhow::Result<BuiltDcp> {
    let interop = standard == Standard::Interop;
    std::fs::create_dir_all(dir)?;
    let fps = FrameRate::FPS_24;
    let (pic_key, snd_key) = if spec.encrypt {
        (Some(ContentKey::generate()), Some(ContentKey::generate()))
    } else {
        (None, None)
    };

    // Picture: a moving gradient, encoded in parallel.
    let params = J2kParams::cinema_2k(100, fps);
    let frames: Vec<Vec<u8>> = (0..spec.frames)
        .into_par_iter()
        .map(|n| {
            let mut img = Xyz12Image::new(1998, 1080);
            for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let (x, y) = (i as u32 % 1998, i as u32 / 1998);
                let v = ((x + n * 30) % 1998 * 3000 / 1998 + 400) as u16;
                *px = [v, (y * 3000 / 1080 + 400) as u16, 1800];
            }
            spec.encoder.encode(&img, &params).expect("encode")
        })
        .collect();
    let pic_id = Uuid::new_v4();
    let pic_name = format!("j2c_{pic_id}.mxf");
    let opts = WriterOptions {
        asset_id: pic_id,
        key: pic_key.clone(),
        interop,
        ..WriterOptions::default()
    };
    let mut w = TrackFileWriter::create(
        &dir.join(&pic_name),
        Essence::Picture(PictureInfo { edit_rate: fps }),
        opts,
    )?;
    for f in &frames {
        w.write_frame(f)?;
    }
    w.finish()?;

    // Sound: 1 kHz on L/R/C at -20 dBFS, silence elsewhere, 6 channels × 24-bit.
    let snd_id = Uuid::new_v4();
    let snd_name = format!("pcm_{snd_id}.mxf");
    let mca = Mca::standard(Soundfield::FiveOne, 6, "en");
    let sound_configuration = mca.soundfield.cpl_configuration(&mca.channels);
    let info = SoundInfo {
        edit_rate: fps,
        sample_rate: 48_000,
        channels: 6,
        channel_assignment: None,
        mca: (!interop).then_some(mca.into()),
    };
    let opts = WriterOptions {
        asset_id: snd_id,
        key: snd_key.clone(),
        interop,
        ..WriterOptions::default()
    };
    let mut w = TrackFileWriter::create(&dir.join(&snd_name), Essence::Sound(info), opts)?;
    for n in 0..spec.frames {
        let mut block = Vec::with_capacity(2000 * 6 * 3);
        for s in 0..2000u32 {
            let t = (n * 2000 + s) as f32 / 48_000.0;
            let v = ((2.0 * std::f32::consts::PI * 1000.0 * t).sin() * 0.1 * 8_388_607.0) as i32;
            for ch in 0..6 {
                let sample = if ch < 3 { v } else { 0 };
                block.extend_from_slice(&sample.to_le_bytes()[..3]);
            }
        }
        w.write_frame(&block)?;
    }
    w.finish()?;

    let n = spec.frames as u64;
    let asset = |id, key: &Option<ContentKey>| ReelAsset {
        id,
        annotation: None,
        edit_rate: (24, 1),
        intrinsic_duration: n,
        entry_point: 0,
        duration: n,
        key_id: key.as_ref().map(|k| k.id),
        hash: None,
    };
    let now = Timestamp::now();
    let mut cpl = Cpl {
        id: Uuid::new_v4(),
        annotation: Some(spec.title.clone()),
        issue_date: now,
        issuer: "KDCP test".into(),
        creator: "KDCP test".into(),
        content_title: spec.title.clone(),
        content_kind: ContentKind::Test,
        content_version_id: format!("urn:uuid:{}", Uuid::new_v4()),
        content_version_label: format!(
            "{}_{}",
            spec.title,
            now.to_string().get(..10).unwrap_or_default()
        ),
        ratings: vec![],
        reels: vec![Reel {
            id: Uuid::new_v4(),
            picture: Some(PictureAsset {
                asset: asset(pic_id, &pic_key),
                frame_rate: (24, 1),
                screen_aspect: (1998, 1080),
                stereo: false,
            }),
            sound: Some(asset(snd_id, &snd_key)),
            subtitle: None,
            subtitle_language: None,
            immersive: None,
            // Bv2.1 / libdcp: FFOC at offset 1 of the first reel, LFOC on the last frame.
            markers: Some(ReelMarkers {
                id: Uuid::new_v4(),
                markers: vec![
                    Marker {
                        label: "FFOC".into(),
                        offset: 1,
                    },
                    Marker {
                        label: "LFOC".into(),
                        offset: n - 1,
                    },
                ],
            }),
        }],
        metadata: (!interop).then(|| CompositionMetadata {
            id: Uuid::new_v4(),
            full_title: spec.title.clone(),
            title_language: "en".into(),
            release_territory: "US".into(),
            version_number: 1,
            chain: None,
            distributor: None,
            facility: Some("KDCP".into()),
            main_sound_configuration: sound_configuration,
            main_sound_sample_rate: 48_000,
            stored_area: (1998, 1080),
            active_area: (1998, 1080),
            subtitle_languages: vec![],
            sign_language: None,
        }),
    };
    let tracks = [
        TrackFileEntry {
            id: pic_id,
            file_name: pic_name,
        },
        TrackFileEntry {
            id: snd_id,
            file_name: snd_name,
        },
    ];
    let options = PackageOptions {
        standard,
        signer: spec.signer,
        issuer: "KDCP test".into(),
        creator: "KDCP test".into(),
        annotation: spec.title.clone(),
        issue_date: now,
        ids: &RandomIds,
        annotation_text: true,
    };
    let package = write_package(dir, &mut cpl, &tracks, &options, |_| {})?;
    Ok(BuiltDcp {
        package,
        cpl_id: cpl.id,
        keys: pic_key.into_iter().chain(snd_key).collect(),
    })
}
