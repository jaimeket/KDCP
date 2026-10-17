//! Competitive-gap features (plan §8 "vs easyDCP Creator+"): JPEG2000 copy modes, trimmed
//! track files, server compatibility switches, subtitle fades and merging CPLs.

use std::path::{Path, PathBuf};

use kdcp_core::FrameRate;
use kdcp_dcp::cpl::ContentKind;
use kdcp_dcp::reader::Dcp;
use kdcp_image::Xyz12Image;
use kdcp_j2k::J2kParams;
use kdcp_mxf::TrackFile;
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::{MakeOptions, make_dcp};
use kdcp_project::{Container, Content, Film, Reencode};

/// A folder of `n` conformant 2K-flat codestreams (distinct pictures).
fn j2k_folder(dir: &Path, n: usize) -> (PathBuf, Vec<Vec<u8>>) {
    j2k_folder_sized(dir, n, false)
}

/// Like [`j2k_folder`], at 4K flat (3996×2160) when `four_k`.
fn j2k_folder_sized(dir: &Path, n: usize, four_k: bool) -> (PathBuf, Vec<Vec<u8>>) {
    let folder = dir.join("j2c");
    std::fs::create_dir_all(&folder).unwrap();
    let enc = kdcp_j2k::default_encoder();
    let (params, w, h) = if four_k {
        (
            J2kParams::cinema_4k(250, FrameRate::FPS_24),
            3996u32,
            2160u32,
        )
    } else {
        (J2kParams::cinema_2k(250, FrameRate::FPS_24), 1998, 1080)
    };
    let mut frames = Vec::new();
    for i in 0..n {
        let mut img = Xyz12Image::new(w, h);
        for (k, v) in img.data_mut().iter_mut().enumerate() {
            let x = (k / 3) as u32 % w;
            *v = (((x * 2 + i as u32 * 97) % 3000) + 500) as u16;
        }
        let cs = enc.encode(&img, &params).unwrap();
        std::fs::write(folder.join(format!("frame_{:04}.j2c", i + 1)), &cs).unwrap();
        frames.push(cs);
    }
    (folder, frames)
}

fn film_of(path: &Path) -> Film {
    let mut film = Film::new("Copy Test");
    film.dcp.content_kind = ContentKind::Test;
    film.dcp.frame_rate = Some(FrameRate::FPS_24);
    film.dcp.signed = false;
    let mut c = Content::new(path);
    examine_content(&mut c, film.audio.channels).unwrap();
    film.content.push(c);
    film
}

fn make(film: &Film, out: &Path) -> anyhow::Result<kdcp_pipeline::MadeDcp> {
    make_dcp(
        film,
        &MakeOptions {
            output: Some(out.to_path_buf()),
            overwrite: true,
            ..MakeOptions::default()
        },
    )
}

/// The picture track file of the first reel of the DCP in `dir`.
fn picture_frames(dir: &Path) -> Vec<Vec<u8>> {
    let dcp = Dcp::open(dir).unwrap();
    let id = dcp.cpls[0].cpl.reels[0].picture.as_ref().unwrap().asset.id;
    let mut tf = TrackFile::open(&dcp.assets[&id]).unwrap();
    (0..tf.duration())
        .map(|n| tf.read_frame(n, None).unwrap())
        .collect()
}

#[test]
fn j2k_frames_are_copied_not_encoded() {
    let dir = tempfile::tempdir().unwrap();
    let (folder, source) = j2k_folder(dir.path(), 6);
    let film = film_of(&folder);
    assert!(film.content[0].examined.as_ref().unwrap().j2k);

    // If necessary (the default): every frame is conformant, so all are copied.
    let made = make(&film, &dir.path().join("a")).unwrap();
    assert_eq!((made.frames, made.copied, made.encoded), (6, 6, 0));
    assert!(made.report.as_ref().unwrap().is_ok());
    assert_eq!(picture_frames(&made.dir), source, "bytes are identical");

    // Always: decoded and encoded again.
    let mut again = film.clone();
    again.dcp.reencode = Reencode::Always;
    let made = make(&again, &dir.path().join("b")).unwrap();
    assert_eq!((made.copied, made.encoded), (0, 6));

    // A fade changes the picture, so those frames are encoded and the rest copied.
    let mut fade = film.clone();
    fade.content[0].video.fade_in = 2;
    let made = make(&fade, &dir.path().join("c")).unwrap();
    assert_eq!((made.copied, made.encoded), (4, 2));
    assert_eq!(picture_frames(&made.dir)[5], source[5]);

    // Never: fine when everything can be copied, an error naming the reason when not.
    let mut never = film.clone();
    never.dcp.reencode = Reencode::Never;
    assert_eq!(make(&never, &dir.path().join("d")).unwrap().copied, 6);
    never.dcp.container = Container::Full; // 2048 wide: the 1998 picture would be scaled
    let err = make(&never, &dir.path().join("e")).unwrap_err().to_string();
    assert!(err.contains("can't copy") && err.contains("1998"), "{err}");
    never.dcp.container = Container::Flat;
    never.content[0].video.fade_out = 2;
    assert!(
        make(&never, &dir.path().join("f"))
            .unwrap_err()
            .to_string()
            .contains("fades")
    );
}

#[test]
fn trimmed_j2k_content_writes_only_the_used_frames() {
    let dir = tempfile::tempdir().unwrap();
    let (folder, source) = j2k_folder(dir.path(), 8);
    let mut film = film_of(&folder);
    film.content[0].timing.trim_start = 2;
    film.content[0].timing.trim_end = 3;
    let made = make(&film, &dir.path().join("a")).unwrap();
    assert_eq!((made.frames, made.copied, made.encoded), (3, 3, 0));
    assert_eq!(picture_frames(&made.dir), source[2..5].to_vec());
}

/// Whether the sound MXF carries the ST 429-2 "5.1" channel-layout label.
fn has_51_label(dir: &Path) -> bool {
    let dcp = Dcp::open(dir).unwrap();
    let id = dcp.cpls[0].cpl.reels[0].sound.as_ref().unwrap().id;
    let bytes = std::fs::read(&dcp.assets[&id]).unwrap();
    let label = kdcp_mxf::ul::CHANNELS_51;
    bytes.windows(16).any(|w| w == label)
}

#[test]
fn compatibility_switches() {
    let dir = tempfile::tempdir().unwrap();
    let (folder, _) = j2k_folder(dir.path(), 3);
    let mut film = film_of(&folder);

    // Defaults: SMPTE with MCA labels and the Bv2.1 metadata.
    let normal = make(&film, &dir.path().join("a")).unwrap();
    assert!(
        Dcp::open(&normal.dir).unwrap().cpls[0]
            .cpl
            .metadata
            .is_some()
    );

    // Wild audio off: a 5.1 layout label instead of MCA, and no composition metadata.
    film.dcp.compat.wild_audio = false;
    let wild = make(&film, &dir.path().join("b")).unwrap();
    assert!(Dcp::open(&wild.dir).unwrap().cpls[0].cpl.metadata.is_none());
    assert!(has_51_label(&wild.dir) && !has_51_label(&normal.dir));

    // Interop: AnnotationText is on by default and can be left out everywhere.
    film.dcp.compat.wild_audio = true;
    film.dcp.standard = kdcp_dcp::Standard::Interop;
    let with = make(&film, &dir.path().join("c")).unwrap();
    film.dcp.compat.interop_annotation_text = false;
    let without = make(&film, &dir.path().join("d")).unwrap();
    let xml_files = |d: &Path| -> String {
        std::fs::read_dir(d)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy().to_string();
                n.starts_with("cpl_") || n.starts_with("pkl_") || n == "ASSETMAP"
            })
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect()
    };
    assert!(xml_files(&with.dir).contains("<AnnotationText>"));
    assert!(!xml_files(&without.dir).contains("AnnotationText"));
    assert!(without.report.as_ref().unwrap().is_ok());
    // SMPTE keeps its annotation: the switch is for Interop only.
    film.dcp.standard = kdcp_dcp::Standard::Smpte;
    let smpte = make(&film, &dir.path().join("e")).unwrap();
    assert!(xml_files(&smpte.dir).contains("<AnnotationText>"));
}

#[test]
fn merges_compositions_over_the_same_track_files() {
    let dir = tempfile::tempdir().unwrap();
    let (a_folder, _) = j2k_folder(&dir.path().join("a_src"), 4);
    let (b_folder, _) = j2k_folder(&dir.path().join("b_src"), 3);
    let a = make(&film_of(&a_folder), &dir.path().join("a")).unwrap();
    let mut fb = film_of(&b_folder);
    fb.name = "Second".into();
    let b = make(&fb, &dir.path().join("b")).unwrap();

    let out = dir.path().join("merged");
    let merged = kdcp_pipeline::merge::merge_dcps(
        &[(a.dir.clone(), 0), (b.dir.clone(), 0)],
        &out,
        &kdcp_pipeline::merge::MergeOptions {
            title: Some("Both".into()),
            verify: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!((merged.frames, merged.reels), (7, 2));
    let report = merged.report.as_ref().unwrap();
    assert!(report.is_ok(), "{:#?}", report.findings);
    let dcp = Dcp::open(&out).unwrap();
    let cpl = &dcp.cpls[0].cpl;
    assert_eq!(cpl.content_title, "Both");
    let label = |r: usize, l: &str| {
        cpl.reels[r]
            .markers
            .as_ref()
            .and_then(|m| m.markers.iter().find(|m| m.label == l))
            .map(|m| m.offset)
    };
    assert_eq!(
        (label(0, "FFOC"), label(1, "LFOC"), label(0, "LFOC")),
        (Some(1), Some(2), None)
    );
    // The picture frames are those of the sources, in order.
    let mut got = picture_frames(&a.dir);
    got.extend(picture_frames(&b.dir));
    let pics: Vec<Vec<u8>> = cpl
        .reels
        .iter()
        .flat_map(|r| {
            let id = r.picture.as_ref().unwrap().asset.id;
            let mut tf = TrackFile::open(&dcp.assets[&id]).unwrap();
            (0..tf.duration())
                .map(|n| tf.read_frame(n, None).unwrap())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(pics, got);

    // Different frame rates can't be merged.
    let mut f25 = film_of(&a_folder);
    f25.dcp.frame_rate = Some(FrameRate::FPS_25);
    let c = make(&f25, &dir.path().join("c")).unwrap();
    let err = kdcp_pipeline::merge::merge_dcps(
        &[(a.dir, 0), (c.dir, 0)],
        &dir.path().join("bad"),
        &Default::default(),
        None,
    )
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("frame rates"), "{err}");
}

#[test]
fn mixed_resolution_and_2d_3d_dcps_by_merging() {
    let dir = tempfile::tempdir().unwrap();
    let (two_k, _) = j2k_folder(&dir.path().join("s2"), 3);
    let (four_k, _) = j2k_folder_sized(&dir.path().join("s4"), 2, true);
    let a = make(&film_of(&two_k), &dir.path().join("a")).unwrap();
    let mut f4 = film_of(&four_k);
    f4.dcp.resolution = kdcp_project::Resolution::FourK;
    let b = make(&f4, &dir.path().join("b")).unwrap();
    assert_eq!(b.copied, 2, "4K frames are copied too");
    let mut f3 = film_of(&two_k);
    f3.dcp.three_d = true;
    let c = make(&f3, &dir.path().join("c")).unwrap();
    assert_eq!(c.copied, 6, "both eyes");

    let merged = kdcp_pipeline::merge::merge_dcps(
        &[(a.dir, 0), (b.dir, 0), (c.dir, 0)],
        &dir.path().join("m"),
        &kdcp_pipeline::merge::MergeOptions {
            verify: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!((merged.frames, merged.reels), (8, 3));
    assert_eq!(merged.warnings.len(), 2, "{:?}", merged.warnings);
    let report = merged.report.as_ref().unwrap();
    assert!(report.is_ok(), "{:#?}", report.findings);
    let cpl = &Dcp::open(&merged.dir).unwrap().cpls[0].cpl;
    let pic = |i: usize| cpl.reels[i].picture.as_ref().unwrap();
    assert_eq!(pic(0).screen_aspect, (1998, 1080));
    assert_eq!(pic(1).screen_aspect, (3996, 2160));
    assert_eq!((pic(0).stereo, pic(2).stereo), (false, true));
}
