//! Phase 5: DCPs made by the pipeline play back correctly: picture and sound line up
//! frame by frame, playback runs in real time without dropping frames, and encrypted DCPs
//! play once a KDM's keys are loaded.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{ChainSpec, Signer, generate_chain};
use kdcp_j2k::{J2kDecoder, OpenJpeg};
use kdcp_kdm::{Kdm, KdmKey, KdmRequest};
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::{MakeOptions, make_dcp};
use kdcp_playback::{AudioMode, Composition, Options, Playback, Quality, list_cpls, open_dcp};
use kdcp_project::{Content, Film};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, require};

fn signer() -> Signer {
    generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))
    .unwrap()
}

/// A 3 s 24 fps clip: every second starts with 3 bright frames and a 0.1 s 1 kHz beep.
fn sync_clip(dir: &Path) -> Option<PathBuf> {
    require(Tool::Ffmpeg)?;
    Some(
        generate_clip(
            dir,
            "sync.mov",
            &ClipSpec {
                width: 640,
                height: 360,
                frame_rate: "24".into(),
                seconds: 3.0,
                source: "color=c=black".into(),
                video_filter: Some("geq=lum='if(lt(mod(T,1),0.125),235,16)':cb=128:cr=128".into()),
                audio_lavfi: Some("aevalsrc='if(lt(mod(t,1),0.125),sin(2*PI*1000*t)*0.5,0)|if(lt(mod(t,1),0.125),sin(2*PI*1000*t)*0.5,0)':s=48000:d=3".into()),
                ..ClipSpec::default()
            },
        )
        .unwrap(),
    )
}

fn make(dir: &Path, encrypted: bool) -> Option<(PathBuf, Film)> {
    let clip = sync_clip(dir)?;
    let mut film = Film::new("Sync");
    film.dcp.content_kind = kdcp_dcp::cpl::ContentKind::Test;
    film.dcp.frame_rate = Some(kdcp_core::FrameRate::FPS_24);
    film.dcp.encrypted = encrypted;
    let mut c = Content::new(clip);
    examine_content(&mut c, film.audio.channels).unwrap();
    film.content.push(c);
    let project = dir.join("project");
    film.save(&project).unwrap();
    let s = signer();
    let made = make_dcp(
        &film,
        &MakeOptions {
            project_dir: Some(project),
            signer: Some(&s),
            ..MakeOptions::default()
        },
    )
    .unwrap();
    Some((made.dir, film))
}

#[test]
fn picture_and_sound_line_up_frame_by_frame() {
    let dir = tempfile::tempdir().unwrap();
    let Some((dcp_dir, _)) = make(dir.path(), false) else {
        return;
    };
    let dcp = open_dcp(&dcp_dir).unwrap();
    let comp = Composition::open(&dcp, 0).unwrap();
    assert_eq!((comp.frames, comp.fps, comp.sample_rate), (72, 24, 48_000));
    let mut mismatches = Vec::new();
    for f in 0..comp.frames {
        let img = OpenJpeg.decode(&comp.picture_frame(f).unwrap(), 3).unwrap();
        let y: f64 = img
            .data()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| p[1] as f64)
            .sum::<f64>()
            / (img.data().len() / 3) as f64;
        let flash = y > 1500.0;
        let sound = comp.sound_frame(f).unwrap().unwrap();
        let rms = (sound.iter().map(|s| (s * s) as f64).sum::<f64>() / sound.len() as f64).sqrt();
        let beep = rms > 0.05;
        if flash != beep {
            mismatches.push((f, y, rms));
        }
    }
    assert!(
        mismatches.is_empty(),
        "sync mismatches (frame, Y code, rms): {mismatches:?}"
    );
    // 3 flashes per second (0.125 s at 24 fps).
    let flashes = (0..comp.frames)
        .filter(|f| {
            let img = OpenJpeg
                .decode(&comp.picture_frame(*f).unwrap(), 3)
                .unwrap();
            img.data()
                .as_chunks::<3>()
                .0
                .iter()
                .map(|p| p[1] as f64)
                .sum::<f64>()
                / (img.data().len() / 3) as f64
                > 1500.0
        })
        .count();
    assert_eq!(flashes, 9);
}

#[test]
fn plays_in_real_time_without_dropping_frames() {
    let dir = tempfile::tempdir().unwrap();
    let Some((dcp_dir, _)) = make(dir.path(), false) else {
        return;
    };
    let dcp = open_dcp(&dcp_dir).unwrap();
    let comp = Arc::new(Composition::open(&dcp, 0).unwrap());
    let mut p = Playback::new(
        comp,
        Options {
            audio: AudioMode::Null,
            quality: Quality::Full,
            ..Options::default()
        },
    );
    // First frame appears while paused.
    let deadline = Instant::now() + Duration::from_secs(10);
    while p.tick().is_none() {
        assert!(Instant::now() < deadline, "no first frame");
        std::thread::sleep(Duration::from_millis(5));
    }
    let first = p.current().unwrap();
    assert_eq!((first.index, first.width, first.height), (0, 1998, 1080));
    assert_eq!(first.rgba.len(), 1998 * 1080 * 4);

    // Let the decode ring fill, then play 1.5 s and watch the frames advance.
    p.play();
    // The clock starts after a short pre-roll (the decode ring filling); measure from there.
    let deadline = Instant::now() + Duration::from_secs(15);
    while p.position() == 0 {
        p.tick();
        assert!(Instant::now() < deadline, "clock never started");
        std::thread::sleep(Duration::from_millis(2));
    }
    let start = Instant::now();
    let mut shown = Vec::new();
    while start.elapsed() < Duration::from_millis(1500) {
        if let Some(f) = p.tick() {
            shown.push(f.index);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let pos = p.position();
    let expected = (1.5 * 24.0) as i64;
    assert!(
        (pos as i64 - expected).abs() <= 6,
        "position {pos} after 1.5 s"
    );
    assert!(
        shown.windows(2).all(|w| w[0] < w[1]),
        "frames must advance: {shown:?}"
    );
    let stats = p.stats();
    assert!(
        stats.dropped <= 3,
        "dropped {} of ~36 ({stats:?})",
        stats.dropped
    );
    p.pause();
    let paused_at = p.position();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(p.position(), paused_at, "the clock stops when paused");
    p.seek(60);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if p.tick().is_some_and(|f| f.index == 60) {
            break;
        }
        assert!(Instant::now() < deadline, "seek did not show frame 60");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn encrypted_dcp_needs_and_accepts_a_kdm() {
    let dir = tempfile::tempdir().unwrap();
    let Some((dcp_dir, film)) = make(dir.path(), true) else {
        return;
    };
    let _ = film;
    let dcp = open_dcp(&dcp_dir).unwrap();
    let infos = list_cpls(&dcp);
    assert!(infos[0].encrypted);
    let comp = Arc::new(Composition::open(&dcp, 0).unwrap());
    assert!(matches!(
        comp.picture_frame(0),
        Err(kdcp_playback::Error::NeedsKey(_))
    ));
    assert_eq!(comp.missing_keys().len(), 2);

    // A KDM for the player's own certificate, with the keys from the project.
    let from = Timestamp::now().add_seconds(-3600);
    let maker = generate_chain(&ChainSpec::kdcp_signer(from)).unwrap();
    let player = generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap();
    let store = kdcp_project::keys::KeyStore::load(&dir.path().join("project")).unwrap();
    let keys: Vec<KdmKey> = store
        .keys
        .iter()
        .map(|k| {
            let mut key = [0u8; 16];
            for (i, b) in key.iter_mut().enumerate() {
                *b = u8::from_str_radix(&k.key[2 * i..2 * i + 2], 16).unwrap();
            }
            KdmKey {
                key_type: k.kind.clone(),
                key_id: k.id,
                key,
            }
        })
        .collect();
    let build = |not_after: Timestamp| {
        kdcp_kdm::build(
            &KdmRequest {
                cpl_id: infos[0].id,
                content_title: &infos[0].title,
                annotation: None,
                keys: &keys,
                recipient: player.chain.leaf(),
                not_valid_before: from,
                not_valid_after: not_after,
                issue_date: from,
                content_authenticator: None,
                disable_forensic_picture: false,
                disable_forensic_audio: false,
                protect_data_channels: false,
                formulation: kdcp_kdm::Formulation::default(),
                trusted_devices: &[],
            },
            &maker,
        )
        .unwrap()
    };
    // An expired KDM is refused; a current one works.
    let expired = Kdm::parse(&build(from.add_seconds(60))).unwrap();
    assert!(
        expired
            .validate(player.chain.leaf(), Some(infos[0].id), Timestamp::now())
            .is_err()
    );
    let kdm = Kdm::parse(&build(Timestamp::now().add_seconds(86_400))).unwrap();
    kdm.validate(player.chain.leaf(), Some(infos[0].id), Timestamp::now())
        .unwrap();
    comp.add_keys(&kdm.decrypt(&player.key).unwrap());
    assert!(comp.missing_keys().is_empty());
    let cs = comp.picture_frame(0).unwrap();
    assert!(OpenJpeg.decode(&cs, 2).is_ok());
    assert!(comp.sound_frame(0).unwrap().is_some());
    let _ = Uuid::nil();
}

/// Swap that runs away stops playback with a reason and frees the frames; play tries again.
#[test]
fn stops_when_memory_runs_out_and_can_try_again() {
    use kdcp_core::memory::MemoryGuard;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SWAP: AtomicU64 = AtomicU64::new(0);

    let dir = tempfile::tempdir().unwrap();
    let Some((dcp_dir, _)) = make(dir.path(), false) else {
        return;
    };
    let dcp = open_dcp(&dcp_dir).unwrap();
    let comp = Arc::new(Composition::open(&dcp, 0).unwrap());
    let opts = Options {
        audio: AudioMode::Null,
        ..Options::default()
    };
    let guard = || MemoryGuard::simulated(|| SWAP.load(Ordering::Relaxed));
    let mut p = Playback::guarded(comp, opts, guard);
    fn wait(p: &mut Playback, what: &str, done: impl Fn(&Playback) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(p) {
            p.tick();
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    p.play();
    wait(&mut p, "it never played", |p| p.position() > 0);

    SWAP.store(9 << 30, Ordering::Relaxed);
    wait(&mut p, "it never stopped", |p| !p.is_playing());
    assert!(p.out_of_memory());
    assert!(p.error().unwrap().contains("running out of memory"));
    let at = p.position();

    // Refused while the decoders are still ending, so ask until it is taken.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !p.is_playing() {
        assert!(Instant::now() < deadline, "it never started again");
        p.play();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(p.error(), None);
    wait(&mut p, "it didn't go on", |p| p.position() > at);
}
