//! Phase 15: immersive audio (IAB) made elsewhere, packaged in a DCP with its sync signal, and
//! kept in step through encryption, editing, merging and version files. The bitstream is synthetic
//! (valid frames without sound); no real mix or cinema processor has been tried.

use std::path::Path;

use kdcp_core::{FrameRate, Timestamp, Uuid};
use kdcp_crypto::{ChainSpec, Signer, generate_chain};
use kdcp_dcp::cpl::ContentKind;
use kdcp_dcp::reader::Dcp;
use kdcp_kdm::KdmKey;
use kdcp_mxf::sync::{self, SyncUnit};
use kdcp_mxf::{Descriptor, TrackFile};
use kdcp_pipeline::edit::{EditContext, EditOptions, Encryption, SubtitleEdit, edit_dcp};
use kdcp_pipeline::examine::examine_content;
use kdcp_pipeline::merge::{MergeOptions, merge_dcps};
use kdcp_pipeline::{MadeDcp, MakeOptions, kdm, make_dcp};
use kdcp_project::{Content, Film, ImmersiveAudio, ReelMode, Reference};
use kdcp_testkit::{ClipSpec, Tool, generate_clip, iab, require, run_tool};

const FPS: u32 = 24;
const REEL: usize = 48;

/// Two reels of two seconds, and the frames the DCP should play: from two files that don't end
/// where the reels do, the first with a five-frame leader.
fn film(dir: &Path) -> (Film, Vec<Vec<u8>>) {
    let mut film = Film::new("Immersive Test");
    film.dcp.content_kind = ContentKind::Test;
    film.dcp.frame_rate = Some(FrameRate::FPS_24);
    film.dcp.reels = ReelMode::ByContent;
    film.isdcf.rating = Some("NR".into());
    film.audio.channels = 16;
    for name in ["a.mov", "b.mov"] {
        let spec = ClipSpec {
            seconds: 2.0,
            frame_rate: "24".into(),
            ..ClipSpec::default()
        };
        let mut c = Content::new(generate_clip(dir, name, &spec).unwrap());
        examine_content(&mut c, 16).unwrap();
        film.content.push(c);
    }
    let frames = iab::frames(105, FPS);
    let files = [dir.join("one.mxf"), dir.join("two.mxf")];
    iab::write(&files[0], &frames[..65], FPS, 5);
    iab::write(&files[1], &frames[65..], FPS, 0);
    film.immersive_audio = Some(ImmersiveAudio {
        files: files.to_vec(),
    });
    (film, frames[5..5 + 2 * REEL].to_vec())
}

fn signers() -> (Signer, Signer) {
    let from = Timestamp::now().add_seconds(-86_400);
    (
        generate_chain(&ChainSpec::kdcp_signer(from)).unwrap(),
        generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap(),
    )
}

fn make(film: &Film, project: &Path, signer: &Signer) -> anyhow::Result<MadeDcp> {
    let opts = MakeOptions {
        project_dir: Some(project.to_path_buf()),
        signer: Some(signer),
        overwrite: true,
        ..MakeOptions::default()
    };
    make_dcp(film, &opts)
}

fn accept(dcp: &Path) {
    std::thread::scope(|s| {
        s.spawn(|| {
            if require(Tool::ClairMeta).is_none() {
                return;
            }
            let args = [
                "check",
                "-type",
                "dcp",
                "-format",
                "json",
                dcp.to_str().unwrap(),
            ];
            let out = run_tool(Tool::ClairMeta, &args).unwrap();
            let r: serde_json::Value =
                serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
            let errors: Vec<String> = r["checks"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|c| c["errors"].as_array().cloned().unwrap_or_default())
                .filter(|e| matches!(e["criticality"].as_str(), Some("ERROR" | "WARNING")))
                .map(|e| e["message"].to_string())
                .collect();
            assert!(errors.is_empty(), "ClairMeta: {errors:#?}");
        });
        s.spawn(|| {
            if require(Tool::DcpVerify).is_none() {
                return;
            }
            let out = run_tool(Tool::DcpVerify, &["-q", dcp.to_str().unwrap()]).unwrap();
            let real: Vec<&str> = out
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.contains("because it is encrypted"))
                .collect();
            assert!(real.is_empty(), "dcpverify: {real:#?}");
        });
    });
}

/// The immersive frames a composition plays; checks that the sync signal of every sound frame
/// names its file and position. `folders` are searched for the track files.
fn played(folders: &[&Path], keys: &[KdmKey]) -> Vec<Vec<u8>> {
    let dcps: Vec<Dcp> = folders.iter().map(|d| Dcp::open(d).unwrap()).collect();
    let open = |id: Uuid| {
        let path = dcps.iter().find_map(|d| d.assets.get(&id)).unwrap();
        let tf = TrackFile::open(path).unwrap();
        let key = tf
            .key_id()
            .map(|k| keys.iter().find(|x| x.key_id == k).expect("the key").key);
        (tf, key)
    };
    let mut out = Vec::new();
    for reel in &dcps[0].cpls[0].cpl.reels {
        let (ia, sound) = (
            reel.immersive.as_ref().unwrap(),
            reel.sound.as_ref().unwrap(),
        );
        assert_eq!(ia.duration, sound.duration);
        assert_eq!(ia.key_id.is_some(), sound.key_id.is_some());
        let (mut tf, key) = open(ia.id);
        assert!(matches!(
            tf.descriptor(),
            Descriptor::Immersive {
                first_frame: 0,
                max_objects: Some(118),
                ..
            }
        ));
        let (mut pcm, pcm_key) = open(sound.id);
        for f in 0..ia.duration {
            out.push(tf.read_frame(ia.entry_point + f, key.as_ref()).unwrap());
            let unit = sound.entry_point + f;
            let block = pcm.read_frame(unit, pcm_key.as_ref()).unwrap();
            let s = SyncUnit::read(&block, 16, 48_000).expect("a sync packet");
            assert!(
                s.matches(sound.id, unit, FrameRate::FPS_24),
                "frame {f}: {s:?}"
            );
        }
    }
    out
}

#[test]
fn immersive_audio_is_packaged_and_survives_edits() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let (mut film, want) = film(d);
    let (signer, own) = signers();
    let plain = make(&film, &d.join("plain"), &signer).unwrap();
    assert!(
        plain.report.as_ref().unwrap().is_ok(),
        "{:#?}",
        plain.report
    );
    assert_eq!(plain.warnings.len(), 1, "{:?}", plain.warnings);
    assert!(plain.warnings[0].contains("lasts 100 frames and the DCP 96"));
    assert!(plain.name.contains("_51-IAB_"), "{}", plain.name);
    accept(&plain.dir);
    assert!(played(&[&plain.dir], &[]) == want);
    let dcp = Dcp::open(&plain.dir).unwrap();
    let m = dcp.cpls[0].cpl.metadata.as_ref().unwrap();
    assert_eq!(
        m.main_sound_configuration,
        "51/L,R,C,LFE,Ls,Rs,HI,VIN,-,-,-,-,-,FSKSync,-,-"
    );
    assert!(
        !dcp.cpls[0].xml.contains("Dolby"),
        "only the namespace's URL"
    );

    // Encrypted: its own key, of the type KDMs have for it.
    film.dcp.encrypted = true;
    let project = d.join("secret");
    let made = make(&film, &project, &signer).unwrap();
    assert!(made.report.as_ref().unwrap().is_ok(), "{:#?}", made.report);
    accept(&made.dir);
    let cpls = kdm::project_cpls(&project).unwrap();
    let source = kdm::project_source(&project, &cpls[0]).unwrap();
    let kinds: Vec<&str> = source.keys.iter().map(|k| k.key_type.as_str()).collect();
    assert_eq!(kinds.len(), 3, "{kinds:?}");
    assert!(kinds.contains(&"MDEK"));
    assert!(source.data_channels, "marks would damage the sync signal");
    assert!(played(&[&made.dir], &source.keys) == want);
    let now = Timestamp::now();
    let xml = kdm::self_kdm(&source, &own, &signer, now).unwrap().xml;
    assert!(
        xml.contains("<KeyType scope=\"http://www.dolby.com/cp850/2012/KDM#kdm-key-type\">MDEK<")
    );
    assert!(xml.contains("#mrkflg-audio-disable-above-channel-12<"));
    let kdm_file = d.join("kdm.xml");
    std::fs::write(&kdm_file, xml).unwrap();
    let keys = kdm::open_kdm(&kdm_file, &own, made.cpl_id, now).unwrap();

    // Edits. Whatever is rewritten, the frames and the sync signal stay in step.
    let edit = |src: &Path, name: &str, keys: &[KdmKey], opts: EditOptions| {
        let ctx = EditContext {
            signer: Some(&signer),
            keys: keys.to_vec(),
            dkdm: Some((own.chain.leaf(), &signer)),
            verify: true,
            ..EditContext::default()
        };
        let done = edit_dcp(src, 0, &d.join(name), &opts, &ctx).unwrap();
        assert!(
            done.report.as_ref().unwrap().is_ok(),
            "{name}: {:#?}",
            done.report
        );
        accept(&done.dir);
        let mut all = keys.to_vec();
        if let Some(p) = &done.dkdm {
            all.extend(kdm::open_kdm(p, &own, done.cpl_id, now).unwrap());
        }
        (played(&[&done.dir], &all), done)
    };
    let default = EditOptions::default;
    let trim = EditOptions {
        trim_start: 10,
        trim_end: 12,
        ..default()
    };
    assert!(edit(&plain.dir, "trimmed", &[], trim.clone()).0 == want[10..84]);
    let rewrite = EditOptions {
        rewrite: true,
        ..trim.clone()
    };
    assert!(edit(&plain.dir, "rewritten", &[], rewrite).0 == want[10..84]);
    let join = EditOptions {
        join: vec![(1, 2)],
        encryption: Encryption::Encrypt,
        ..default()
    };
    let (frames, joined) = edit(&plain.dir, "joined", &[], join);
    assert!(frames == want && joined.reels == 1);
    let split = EditOptions {
        split_at: vec![24],
        ..default()
    };
    let (frames, split) = edit(&plain.dir, "split", &[], split);
    assert!(frames == want && split.reels == 3);
    let rekey = EditOptions {
        encryption: Encryption::Rekey,
        ..default()
    };
    assert!(edit(&made.dir, "rekeyed", &keys, rekey).0 == want);
    let open = EditOptions {
        encryption: Encryption::Decrypt,
        ..trim
    };
    let (frames, opened) = edit(&made.dir, "opened", &keys, open);
    assert!(frames == want[10..84] && opened.dkdm.is_none());

    // Merging keeps it, and says when a reel has none.
    let mut bare = film.clone();
    bare.immersive_audio = None;
    bare.dcp.encrypted = false;
    let bare = make(&bare, &d.join("bare"), &signer).unwrap();
    assert!(!bare.name.contains("IAB"));
    let merge = |parts: [&Path; 2], name: &str| {
        let parts = parts.map(|p| (p.to_path_buf(), 0));
        let opts = MergeOptions {
            verify: true,
            ..MergeOptions::default()
        };
        merge_dcps(&parts, &d.join(name), &opts, Some(&signer)).unwrap()
    };
    let twice = merge([&plain.dir, &d.join("trimmed")], "twice");
    assert!(twice.report.unwrap().is_ok() && twice.warnings.is_empty());
    assert!(played(&[&twice.dir], &[]) == [&want[..], &want[10..84]].concat());
    let mixed = merge([&plain.dir, &bare.dir], "mixed");
    assert!(
        mixed
            .warnings
            .iter()
            .any(|w| w.contains("2 of 4 reels have immersive audio")),
        "{:?}",
        mixed.warnings
    );

    // A version file adds it to a DCP made without; one with only new sound drops the OV's.
    let mut vf = film.clone();
    vf.reference = Some(Reference {
        path: bare.dir.clone(),
        cpl: None,
    });
    let added = make(&vf, &d.join("vf"), &signer).unwrap();
    let store = kdcp_project::keys::KeyStore::load(&d.join("vf")).unwrap();
    assert!(store.of_kind("MDEK").is_some());
    let cpls = kdm::project_cpls(&d.join("vf")).unwrap();
    let source = kdm::project_source(&d.join("vf"), &cpls[0]).unwrap();
    assert!(played(&[&added.dir, &bare.dir], &source.keys) == want);
    vf.dcp.encrypted = false;
    vf.immersive_audio = None;
    vf.reference = Some(Reference {
        path: plain.dir.clone(),
        cpl: None,
    });
    let dubbed = make(&vf, &d.join("dub"), &signer).unwrap();
    assert!(dubbed.warnings.iter().any(|w| w.contains("leaves out")));
    let dcp = Dcp::open(&dubbed.dir).unwrap();
    assert!(dcp.cpls[0].cpl.reels.iter().all(|r| r.immersive.is_none()));
}

#[test]
fn unsuitable_files_and_settings_are_refused() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let (film, _) = film(d);
    let (signer, _) = signers();
    let error = |change: &dyn Fn(&mut Film), why: &str| {
        let mut f = film.clone();
        change(&mut f);
        let e = make(&f, &d.join("p"), &signer).map(|_| ()).expect_err(why);
        let e = format!("{e:#}");
        assert!(e.contains(why), "expected {why:?} in {e:?}");
        assert!(!e.contains("Dolby"));
    };
    error(&|f| f.audio.channels = 8, "16 sound channels");
    error(&|f| f.dcp.standard = kdcp_dcp::Standard::Interop, "SMPTE");
    error(
        &|f| f.dcp.compat.wild_audio = false,
        "needs 6 audio channels",
    );
    error(
        &|f| f.content[0].audio.mapping.set(0, sync::CHANNEL, 1.0),
        "mapped to channel 14",
    );
    error(
        &|f| f.dcp.frame_rate = Some(FrameRate::FPS_25),
        "it runs at 24 fps and the DCP at 25",
    );
    error(
        &|f| f.output_format = kdcp_project::OutputFormat::Imf,
        "only for DCPs",
    );

    let with = |file: &Path, why: &str| {
        error(
            &|f| f.immersive_audio.as_mut().unwrap().files = vec![file.to_path_buf()],
            why,
        );
    };
    let frames = iab::frames(96, FPS);
    let short = d.join("short.mxf");
    iab::write(&short, &frames[..90], FPS, 0);
    with(&short, "lasts 90 frames and the DCP 96");
    with(&d.join("a.mov"), "not an immersive audio track file");
    let mut bad = frames.clone();
    // Not one of the frames checked at the start: found while copying, before any encoding.
    bad[20][0] = 7;
    let broken = d.join("broken.mxf");
    iab::write(&broken, &bad, FPS, 0);
    with(&broken, "frame 20 is not an immersive audio (IAB) frame");

    // Sound that lost its sync signal, or carries another file's, is reported.
    let made = make(&film, &d.join("p"), &signer).unwrap();
    let dcp = Dcp::open(&made.dir).unwrap();
    let sound = dcp.cpls[0].cpl.reels[0].sound.as_ref().unwrap();
    let path = &dcp.assets[&sound.id];
    let mut bytes = std::fs::read(path).unwrap();
    // The first block of PCM follows the body partition pack.
    let at = 16_384 + 140 + 20;
    let mut block = bytes[at..at + 2000 * 48].to_vec();
    assert!(SyncUnit::read(&block, 16, 48_000).is_some());
    let mut check = |fill: &mut dyn FnMut(&mut [u8]), code: &str| {
        fill(&mut block);
        bytes[at..at + block.len()].copy_from_slice(&block);
        std::fs::write(path, &bytes).unwrap();
        let report = kdcp_dcp::verify::verify(
            &made.dir,
            &kdcp_dcp::verify::Options {
                check_hashes: false,
                ..Default::default()
            },
        );
        let codes: Vec<&str> = report.errors().map(|f| f.code).collect();
        assert_eq!(codes, [code]);
    };
    let mut other = sync::SyncSignal::new(Uuid::new_v4(), FrameRate::FPS_24, 48_000).unwrap();
    check(&mut |b| other.fill(b, 16), "immersive-wrong-sync");
    check(&mut |b| b.fill(0), "immersive-no-sync");
}

/// Subtitles added to a DCP with immersive audio don't touch it.
#[test]
fn a_new_subtitle_track_leaves_it_alone() {
    if require(Tool::Ffmpeg).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let (film, want) = film(d);
    let (signer, _) = signers();
    let made = make(&film, &d.join("p"), &signer).unwrap();
    let srt = d.join("s.srt");
    std::fs::write(&srt, "1\n00:00:00,500 --> 00:00:03,500\nHola\n").unwrap();
    let opts = EditOptions {
        subtitles: SubtitleEdit::Set {
            path: srt,
            language: Some("es".into()),
            replace: false,
            size: 42,
        },
        ..EditOptions::default()
    };
    let ctx = EditContext {
        signer: Some(&signer),
        verify: true,
        ..EditContext::default()
    };
    let done = edit_dcp(&made.dir, 0, &d.join("out"), &opts, &ctx).unwrap();
    // Not for ClairMeta and dcpverify: any subtitle is too early for them in a four-second film.
    assert!(done.report.unwrap().is_ok());
    assert!(played(&[&done.dir], &[]) == want);
    let ids = |p: &Path| -> Vec<Uuid> {
        let dcp = Dcp::open(p).unwrap();
        let reels = dcp.cpls[0].cpl.reels.iter();
        reels.map(|r| r.immersive.as_ref().unwrap().id).collect()
    };
    assert_eq!(ids(&made.dir), ids(&done.dir), "the same files");
}
