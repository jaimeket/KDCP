//! Phase 12: editing existing DCPs. Every result goes through [`accept`]: our verifier, ClairMeta
//! and dcpverify; and [`Content`] compares it with the source frame by frame, so a picture or a
//! sound block that wasn't meant to change is byte-identical.

use std::path::{Path, PathBuf};

use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{ChainSpec, Signer, generate_chain};
use kdcp_dcp::Standard;
use kdcp_dcp::cpl::{Cpl, ReelAsset};
use kdcp_dcp::reader::Dcp;
use kdcp_j2k::{J2kDecoder, OpenJpeg};
use kdcp_kdm::KdmKey;
use kdcp_mxf::TrackFile;
use kdcp_pipeline::edit::{
    EditContext, EditOptions, EditedDcp, Encryption, PictureEdit, SubtitleEdit, describe_edit,
    edit_dcp,
};
use kdcp_pipeline::{CancelToken, Cancelled, Progress, Stage, kdm};
use kdcp_project::Resolution;
use kdcp_testkit::fixtures::{BuiltFixture, Fixture, build_fixture, build_vf, fixture_frame};
use kdcp_testkit::{Tool, require, run_tool};

struct Lab {
    dir: tempfile::TempDir,
    signer: Signer,
    own: Signer,
}

impl Lab {
    fn new() -> Lab {
        let from = Timestamp::now().add_seconds(-86_400);
        Lab {
            dir: tempfile::tempdir().unwrap(),
            signer: generate_chain(&ChainSpec::kdcp_signer(from)).unwrap(),
            own: generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn build(&self, f: &Fixture) -> BuiltFixture {
        build_fixture(&self.path("source"), f, &self.signer).unwrap()
    }

    /// The fixture's keys, through a DKDM file like the ones users have.
    fn keys(&self, b: &BuiltFixture) -> Vec<KdmKey> {
        let keys: Vec<KdmKey> = b
            .keys
            .iter()
            .map(|(kind, k)| KdmKey {
                key_type: kind.to_string(),
                key_id: k.id,
                key: k.key,
            })
            .collect();
        let now = Timestamp::now();
        let leaf = self.own.chain.leaf();
        let xml =
            kdcp_kdm::build_dkdm(b.cpl.id, "F", &keys, false, leaf, &self.signer, now).unwrap();
        let path = self.path("dkdm.xml");
        std::fs::write(&path, xml).unwrap();
        kdm::open_kdm(&path, &self.own, b.cpl.id, now).unwrap()
    }

    fn context(&self, keys: Vec<KdmKey>) -> EditContext<'_> {
        EditContext {
            signer: Some(&self.signer),
            keys,
            dkdm: Some((self.own.chain.leaf(), &self.signer)),
            verify: true,
            ..EditContext::default()
        }
    }

    fn try_edit(
        &self,
        src: &Path,
        out: &str,
        opts: &EditOptions,
        keys: Vec<KdmKey>,
    ) -> anyhow::Result<EditedDcp> {
        edit_dcp(src, 0, &self.path(out), opts, &self.context(keys))
    }

    /// Edits and accepts the result; returns its content too.
    fn edit(
        &self,
        src: &Path,
        out: &str,
        opts: &EditOptions,
        keys: Vec<KdmKey>,
    ) -> (EditedDcp, Content) {
        let done = self.try_edit(src, out, opts, keys.clone()).unwrap();
        assert!(!self.path(&format!(".{out}.kdcp-edit")).exists());
        accept(&done);
        let mut all = self.result_keys(&done);
        all.extend(keys);
        let content = Content::read(&done.dir, &opts.references, &all);
        (done, content)
    }

    /// The keys in the DKDM an edit wrote.
    fn result_keys(&self, done: &EditedDcp) -> Vec<KdmKey> {
        done.dkdm.as_ref().map_or(Vec::new(), |p| {
            kdm::open_kdm(p, &self.own, done.cpl_id, Timestamp::now()).unwrap()
        })
    }

    fn refuses(&self, src: &Path, opts: &EditOptions, keys: Vec<KdmKey>, why: &str) {
        let e = self.try_edit(src, "refused", opts, keys).unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains(why), "expected {why:?} in {e:?}");
        assert!(!self.path("refused").exists());
        assert!(!self.path(".refused.kdcp-edit").exists());
    }
}

/// Every frame of a composition, decrypted.
struct Content {
    cpl: Cpl,
    /// Per frame, one codestream per eye.
    pictures: Vec<Vec<Vec<u8>>>,
    sound: Vec<Vec<u8>>,
    /// (first frame, end frame, text).
    subtitles: Vec<(u64, u64, String)>,
}

impl Content {
    fn read(dir: &Path, references: &[PathBuf], keys: &[KdmKey]) -> Content {
        let dcps: Vec<Dcp> = std::iter::once(dir)
            .chain(references.iter().map(PathBuf::as_path))
            .map(|d| Dcp::open(d).unwrap())
            .collect();
        let cpl = dcps[0].cpls[0].cpl.clone();
        let open = |a: &ReelAsset| {
            let path = dcps.iter().find_map(|d| d.assets.get(&a.id)).unwrap();
            let file = TrackFile::open(path).unwrap();
            assert_eq!(file.asset_id(), a.id);
            assert_eq!(file.key_id(), a.key_id, "the CPL names the file's key");
            assert_eq!(file.duration(), a.intrinsic_duration);
            let key = a
                .key_id
                .map(|id| keys.iter().find(|k| k.key_id == id).expect("known key").key);
            (file, key)
        };
        let (mut pictures, mut sound) = (Vec::new(), Vec::new());
        for r in &cpl.reels {
            let p = &r.picture.as_ref().unwrap().asset;
            let (mut f, key) = open(p);
            for n in p.entry_point..p.entry_point + p.duration {
                let eyes: &[bool] = if f.is_stereo() {
                    &[false, true]
                } else {
                    &[false]
                };
                pictures.push(
                    eyes.iter()
                        .map(|&e| f.read_eye(n, e, key.as_ref()).unwrap())
                        .collect(),
                );
            }
            let s = r.sound.as_ref().unwrap();
            let (mut f, key) = open(s);
            for n in s.entry_point..s.entry_point + s.duration {
                sound.push(f.read_frame(n, key.as_ref()).unwrap());
            }
        }
        let package = if references.is_empty() {
            kdcp_playback::open_dcp(dir).unwrap()
        } else {
            dcps[0].clone()
        };
        let subtitles = if references.is_empty() {
            let c = kdcp_playback::Composition::open(&package, 0).unwrap();
            c.add_keys(keys);
            c.subtitles()
                .entries
                .iter()
                .map(|e| {
                    let f = |s: f64| (s * 24.0).round() as u64;
                    (f(e.start), f(e.end), e.lines[0].text())
                })
                .collect()
        } else {
            Vec::new()
        };
        Content {
            cpl,
            pictures,
            sound,
            subtitles,
        }
    }

    /// Frames `range` of `source`, untouched, are all this composition is.
    fn is_exactly(&self, source: &Content, range: std::ops::Range<usize>) {
        assert_eq!(self.pictures.len(), range.len());
        assert!(self.pictures == source.pictures[range.clone()], "pictures");
        assert!(self.sound == source.sound[range], "sound");
    }

    fn reels(&self) -> Vec<u64> {
        self.cpl.reels.iter().map(|r| r.duration()).collect()
    }

    fn markers(&self) -> Vec<(String, u64)> {
        let mut at = 0;
        let mut out = Vec::new();
        for r in &self.cpl.reels {
            for m in r.markers.iter().flat_map(|m| &m.markers) {
                out.push((m.label.clone(), at + m.offset));
            }
            at += r.duration();
        }
        out
    }

    fn asset_ids(&self) -> Vec<Uuid> {
        self.cpl
            .reels
            .iter()
            .flat_map(|r| {
                [
                    r.picture.as_ref().map(|p| p.asset.id),
                    r.sound.as_ref().map(|s| s.id),
                    r.subtitle.as_ref().map(|s| s.id),
                ]
            })
            .flatten()
            .collect()
    }
}

fn accept(done: &EditedDcp) {
    let report = done.report.as_ref().unwrap();
    assert!(report.is_ok(), "{:#?}", report.findings);
    // With hashes too.
    let vf = report.findings.iter().any(|f| f.code.contains("reference"));
    assert!(!vf, "{:#?}", report.findings);
    oracles(&done.dir, &[]);
}

/// ClairMeta and dcpverify find nothing wrong (`allowed`: dcpverify messages that are expected).
fn oracles(dcp: &Path, allowed: &[&str]) {
    std::thread::scope(|s| {
        s.spawn(|| clairmeta(dcp));
        s.spawn(|| dcpverify(dcp, allowed));
    });
}

fn clairmeta(dcp: &Path) {
    if require(Tool::ClairMeta).is_none() {
        return;
    }
    let path = dcp.to_str().unwrap();
    let args = ["check", "-type", "dcp", "-format", "json", path];
    let out = run_tool(Tool::ClairMeta, &args).unwrap();
    let report: serde_json::Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    let problems: Vec<String> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|c| c["errors"].as_array().cloned().unwrap_or_default())
        .filter(|e| matches!(e["criticality"].as_str(), Some("ERROR" | "WARNING")))
        .map(|e| e["message"].to_string())
        .collect();
    assert!(
        report["valid"].as_bool().unwrap() && problems.is_empty(),
        "ClairMeta: {problems:#?}"
    );
}

fn dcpverify(dcp: &Path, allowed: &[&str]) {
    if require(Tool::DcpVerify).is_none() {
        return;
    }
    let mut args = vec!["-q"];
    if dcp.join("ASSETMAP").is_file() {
        args.push("--ignore-bv21-smpte");
    }
    args.push(dcp.to_str().unwrap());
    let out = run_tool(Tool::DcpVerify, &args).unwrap();
    let real: Vec<&str> = out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter(|l| !l.contains("could not be checked because it is encrypted"))
        .filter(|l| !allowed.iter().any(|a| l.contains(a)))
        .collect();
    assert!(real.is_empty(), "dcpverify:\n{}", real.join("\n"));
}

const SUBS: [(u64, u64, &str); 4] = [
    (100, 118, "one"),
    (124, 172, "across the split"),
    (190, 215, "two"),
    (250, 280, "three"),
];

#[test]
fn encrypt_rekey_decrypt_round_trip() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![120, 168],
        subtitles: SUBS.to_vec(),
        ..Fixture::default()
    });
    let source = Content::read(&b.dir, &[], &[]);

    let opts = |encryption| EditOptions {
        encryption,
        ..EditOptions::default()
    };
    lab.refuses(&b.dir, &opts(Encryption::Decrypt), vec![], "not encrypted");
    lab.refuses(&b.dir, &opts(Encryption::Rekey), vec![], "not encrypted");
    let (enc, c) = lab.edit(&b.dir, "encrypted", &opts(Encryption::Encrypt), vec![]);
    c.is_exactly(&source, 0..288);
    assert_eq!(c.subtitles, source.subtitles);
    let keys = lab.result_keys(&enc);
    assert_eq!(keys.len(), 3, "picture, sound and subtitle keys");
    assert_ne!(c.cpl.id, b.cpl.id);

    // New keys: every track changes, no key survives.
    lab.refuses(
        &enc.dir,
        &opts(Encryption::Encrypt),
        keys.clone(),
        "already",
    );
    lab.refuses(&enc.dir, &opts(Encryption::Rekey), vec![], "give a KDM");
    let two = keys[..2].to_vec();
    lab.refuses(
        &enc.dir,
        &opts(Encryption::Decrypt),
        two,
        "subtitles, reel 1",
    );
    let mut wrong = keys.clone();
    wrong[0].key[0] ^= 1;
    lab.refuses(&enc.dir, &opts(Encryption::Rekey), wrong, "integrity");
    let (re, c2) = lab.edit(&enc.dir, "rekeyed", &opts(Encryption::Rekey), keys.clone());
    c2.is_exactly(&source, 0..288);
    let new = lab.result_keys(&re);
    assert!(
        new.iter()
            .all(|k| !keys.iter().any(|o| o.key_id == k.key_id))
    );
    assert!(c2.asset_ids().iter().all(|i| !c.asset_ids().contains(i)));

    let (_, c3) = lab.edit(&re.dir, "plain", &opts(Encryption::Decrypt), new);
    c3.is_exactly(&source, 0..288);
    assert_eq!(c3.subtitles, source.subtitles);
    assert!(
        c3.cpl.reels.iter().all(|r| {
            r.picture.as_ref().unwrap().asset.key_id.is_none()
                && r.sound.as_ref().unwrap().key_id.is_none()
                && r.subtitle.as_ref().unwrap().key_id.is_none()
        }),
        "no KeyId left"
    );
}

#[test]
fn trims_point_into_the_files_or_rewrite_them() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![48, 72, 48],
        ..Fixture::default()
    });
    let source = Content::read(&b.dir, &[], &[]);
    let trim = EditOptions {
        trim_start: 10,
        trim_end: 5,
        markers: vec![("FFEC".into(), 60), ("LFEC".into(), 150)],
        ..EditOptions::default()
    };
    let (_, c) = lab.edit(&b.dir, "trimmed", &trim, vec![]);
    c.is_exactly(&source, 10..163);
    assert_eq!(c.reels(), [38, 72, 43]);
    assert_eq!(c.asset_ids(), source.asset_ids(), "only the CPL changes");
    assert_eq!(
        c.markers(),
        [("FFOC", 1), ("FFEC", 50), ("LFEC", 140), ("LFOC", 152)].map(|(l, f)| (l.to_string(), f))
    );

    let rewritten = EditOptions {
        rewrite: true,
        ..trim.clone()
    };
    let (_, c) = lab.edit(&b.dir, "rewritten", &rewritten, vec![]);
    c.is_exactly(&source, 10..163);
    let kept = |c: &Content| {
        let ids = source.asset_ids();
        c.asset_ids().iter().filter(|i| ids.contains(i)).count()
    };
    assert_eq!(kept(&c), 2, "the middle reel is untouched");
    assert!(c.cpl.reels.iter().all(|r| {
        let p = &r.picture.as_ref().unwrap().asset;
        p.entry_point == 0 && p.intrinsic_duration == p.duration
    }));

    // A reel trimmed to nothing goes; a remnant under a second is refused.
    let whole = EditOptions {
        trim_start: 48,
        ..EditOptions::default()
    };
    let (_, c) = lab.edit(&b.dir, "two", &whole, vec![]);
    c.is_exactly(&source, 48..168);
    assert_eq!(c.reels(), [72, 48]);
    let short = EditOptions {
        trim_start: 30,
        ..EditOptions::default()
    };
    lab.refuses(&b.dir, &short, vec![], "18 frame(s)");
}

#[test]
fn credits_markers_survive_a_head_trim() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![96],
        ..Fixture::default()
    });
    let marked = EditOptions {
        markers: [("FFEC", 10), ("FFTC", 12), ("FFMC", 70)]
            .map(|(l, f)| (l.to_string(), f))
            .to_vec(),
        ..EditOptions::default()
    };
    let (first, _) = lab.edit(&b.dir, "marked", &marked, vec![]);
    let trim = EditOptions {
        trim_start: 24,
        ..EditOptions::default()
    };
    let (done, c) = lab.edit(&first.dir, "trimmed", &trim, vec![]);
    let expected = [("FFEC", 0), ("FFOC", 1), ("FFMC", 46), ("LFOC", 71)];
    assert_eq!(c.markers(), expected.map(|(l, f)| (l.to_string(), f)));
    assert!(
        done.notes.iter().any(|n| n.contains("FFTC")),
        "{:?}",
        done.notes
    );
}

#[test]
fn encrypted_trims_without_a_kdm_only_touch_the_cpl() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![60, 60],
        encrypted: true,
        ..Fixture::default()
    });
    let keys = lab.keys(&b);
    let source = Content::read(&b.dir, &[], &keys);
    let trim = EditOptions {
        trim_end: 20,
        ..EditOptions::default()
    };
    let done = lab.try_edit(&b.dir, "blind", &trim, vec![]).unwrap();
    accept(&done);
    assert!(done.dkdm.is_none());
    assert!(
        done.notes.iter().any(|n| n.contains("KDM")),
        "{:?}",
        done.notes
    );
    Content::read(&done.dir, &[], &keys).is_exactly(&source, 0..100);

    // With the KDM the same trim comes with a DKDM for the new composition.
    let (done, c) = lab.edit(&b.dir, "known", &trim, keys);
    c.is_exactly(&source, 0..100);
    assert_eq!(lab.result_keys(&done).len(), 2);

    let split = EditOptions {
        split_at: vec![30],
        ..EditOptions::default()
    };
    lab.refuses(&b.dir, &split, vec![], "give a KDM");
}

#[test]
fn split_and_join_are_inverse() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![288],
        channels: 16,
        subtitles: SUBS.to_vec(),
        encrypted: true,
        ..Fixture::default()
    });
    let keys = lab.keys(&b);
    let source = Content::read(&b.dir, &[], &keys);
    let split = EditOptions {
        split_at: vec![144, 220],
        ..EditOptions::default()
    };
    let (done, c) = lab.edit(&b.dir, "split", &split, keys);
    assert_eq!(c.reels(), [144, 76, 68]);
    c.is_exactly(&source, 0..288);
    // The subtitle across the split is in both reels; the Player shows it without a gap.
    assert_eq!(
        c.subtitles[1..3],
        [
            (124, 144, "across the split".into()),
            (144, 172, "across the split".into())
        ]
    );
    // No file is used by two reels.
    let mut ids = c.asset_ids();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 9);

    let join = EditOptions {
        join: vec![(1, 3)],
        ..EditOptions::default()
    };
    let keys = lab.result_keys(&done);
    let (_, j) = lab.edit(&done.dir, "joined", &join, keys);
    assert_eq!(j.reels(), [288]);
    j.is_exactly(&source, 0..288);
    assert_eq!(
        j.subtitles, source.subtitles,
        "the split subtitle is one again"
    );
    assert_eq!(j.markers(), source.markers());
}

#[test]
fn reels_by_length_with_a_trim() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![50, 70, 40],
        ..Fixture::default()
    });
    let source = Content::read(&b.dir, &[], &[]);
    let opts = EditOptions {
        trim_start: 4,
        reel_frames: Some(48),
        ..EditOptions::default()
    };
    let (_, c) = lab.edit(&b.dir, "even", &opts, vec![]);
    // 156 frames: 48, 48, and the last 12 join the third.
    assert_eq!(c.reels(), [48, 48, 60]);
    c.is_exactly(&source, 4..160);
}

fn decode(cs: &[u8]) -> kdcp_image::Xyz12Image {
    OpenJpeg.decode(cs, 0).unwrap()
}

/// PSNR in dB between 12-bit images.
fn psnr(a: &kdcp_image::Xyz12Image, b: &kdcp_image::Xyz12Image) -> f64 {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()));
    let sum: f64 = a
        .data()
        .iter()
        .zip(b.data())
        .map(|(x, y)| (*x as f64 - *y as f64).powi(2))
        .sum();
    let mse = sum / a.data().len() as f64;
    10.0 * (4095.0f64.powi(2) / mse.max(1e-9)).log10()
}

#[test]
fn reencode_at_a_new_bit_rate_with_everything_else() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![120, 168],
        subtitles: SUBS.to_vec(),
        ..Fixture::default()
    });
    let source = Content::read(&b.dir, &[], &[]);
    let srt = lab.path("es.srt");
    std::fs::write(&srt, "1\n00:00:04,000 --> 00:00:06,000\nHola\n").unwrap();
    let opts = EditOptions {
        picture: Some(PictureEdit {
            bandwidth_mbps: Some(60),
            ..PictureEdit::default()
        }),
        trim_end: 48,
        encryption: Encryption::Encrypt,
        subtitles: SubtitleEdit::Set {
            path: srt,
            language: Some("es".into()),
            replace: true,
            size: 42,
        },
        ..EditOptions::default()
    };
    let (done, c) = lab.edit(&b.dir, "combined", &opts, vec![]);
    assert_eq!((done.encoded, done.cached), (240, 0));
    assert_eq!(c.reels(), [120, 120]);
    assert!(c.sound == source.sound[..240]);
    // It crosses the reel boundary, so each reel holds its part.
    assert_eq!(
        c.subtitles,
        [
            (96, 120, "Hola".to_string()),
            (120, 144, "Hola".to_string())
        ]
    );
    let limit = 60_000_000 / 8 / 24;
    for n in (0..240).step_by(60) {
        assert!(c.pictures[n][0].len() <= limit);
        let q = psnr(&decode(&c.pictures[n][0]), &decode(&source.pictures[n][0]));
        assert!(q >= 45.0, "frame {n}: {q:.1} dB");
    }
    assert!(
        c.cpl.content_title.contains("_EN-ES_"),
        "{}",
        c.cpl.content_title
    );
    let m = c.cpl.metadata.as_ref().unwrap();
    assert_eq!(m.subtitle_languages, ["es"]);
}

#[test]
fn four_k_to_two_k_matches_a_two_k_master() {
    let lab = Lab::new();
    let size = (4096, 1716);
    let b = lab.build(&Fixture {
        size,
        reels: vec![24],
        ..Fixture::default()
    });
    let source = Content::read(&b.dir, &[], &[]);
    let to = |resolution| EditOptions {
        picture: Some(PictureEdit {
            resolution: Some(resolution),
            ..PictureEdit::default()
        }),
        ..EditOptions::default()
    };
    let (_, c) = lab.edit(&b.dir, "two", &to(Resolution::TwoK), vec![]);
    assert!(c.sound == source.sound);
    assert_eq!(c.cpl.reels[0].sound, {
        let mut s = source.cpl.reels[0].sound.clone().unwrap();
        s.hash = c.cpl.reels[0].sound.as_ref().unwrap().hash.clone();
        Some(s)
    });
    assert_eq!(
        c.cpl.reels[0].picture.as_ref().unwrap().screen_aspect,
        (2048, 858)
    );
    assert_eq!(c.cpl.metadata.as_ref().unwrap().stored_area, (2048, 858));
    assert!(c.cpl.content_title.contains("_2K_"));

    // Against the 2K made straight from the 4K original.
    let shrink = |img: &kdcp_image::Xyz12Image| {
        let f = img.data().iter().map(|&v| v as f32).collect();
        let f = kdcp_image::RgbF32Image::from_vec(img.width(), img.height(), f).unwrap();
        let r = kdcp_image::resize::resize(&f, 2048, 858).unwrap();
        let v = r.data().iter().map(|v| (v + 0.5).clamp(0.0, 4095.0) as u16);
        kdcp_image::Xyz12Image::from_vec(2048, 858, v.collect()).unwrap()
    };
    let params = kdcp_j2k::J2kParams::cinema_2k(250, kdcp_core::FrameRate::FPS_24)
        .with_quality(kdcp_j2k::Quality::Standard);
    let encoder = kdcp_j2k::default_encoder();
    for n in [0u64, 13] {
        let original = shrink(&fixture_frame(size, n, false));
        let direct = decode(&encoder.encode(&original, &params).unwrap());
        let edited = decode(&c.pictures[n as usize][0]);
        let (d, e) = (psnr(&direct, &original), psnr(&edited, &original));
        assert!(e > d - 0.5, "frame {n}: edited {e:.2} dB, direct {d:.2} dB");
    }

    let (done, up) = lab.edit(&lab.path("two"), "four", &to(Resolution::FourK), vec![]);
    assert!(done.notes.iter().any(|n| n.contains("no detail")));
    let first = decode(&up.pictures[0][0]);
    assert_eq!((first.width(), first.height()), size);
    assert!(up.cpl.content_title.contains("_4K_"));
}

#[test]
fn a_cancelled_reencode_leaves_nothing_and_resumes() {
    let lab = Lab::new();
    let b = lab.build(&Fixture::default());
    let opts = EditOptions {
        picture: Some(PictureEdit {
            bandwidth_mbps: Some(80),
            ..PictureEdit::default()
        }),
        ..EditOptions::default()
    };
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let progress = move |p: Progress| {
        if p.stage == Stage::Video && p.done == 20 {
            stop.cancel();
        }
    };
    let out = lab.path("out");
    let ctx = EditContext {
        cancel,
        progress: Some(&progress),
        ..lab.context(vec![])
    };
    let e = edit_dcp(&b.dir, 0, &out, &opts, &ctx).unwrap_err();
    assert!(e.is::<Cancelled>(), "{e:#}");
    assert!(!out.exists());
    let (done, _) = lab.edit(&b.dir, "out", &opts, vec![]);
    assert!(done.cached >= 20, "{} cached", done.cached);
    assert_eq!(done.encoded + done.cached, 48);
}

#[test]
fn subtitles_come_and_go() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![120, 168],
        encrypted: true,
        ..Fixture::default()
    });
    let keys = lab.keys(&b);
    let source = Content::read(&b.dir, &[], &keys);
    let srt = lab.path("fr.srt");
    std::fs::write(
        &srt,
        "1\n00:00:04,000 --> 00:00:04,750\nUn\n\n2\n00:00:07,000 --> 00:00:09,000\nDeux\n",
    )
    .unwrap();
    let set = |language: Option<&str>, replace| EditOptions {
        subtitles: SubtitleEdit::Set {
            path: srt.clone(),
            language: language.map(str::to_string),
            replace,
            size: 42,
        },
        ..EditOptions::default()
    };
    lab.refuses(&b.dir, &set(None, false), keys.clone(), "language");
    let (done, c) = lab.edit(&b.dir, "added", &set(Some("fr"), false), keys);
    c.is_exactly(&source, 0..288);
    assert_eq!(
        c.subtitles,
        [(96, 114, "Un".to_string()), (168, 216, "Deux".to_string())]
    );
    assert!(
        c.cpl
            .reels
            .iter()
            .all(|r| r.subtitle.as_ref().unwrap().key_id.is_some())
    );
    assert!(c.cpl.content_title.contains("_EN-FR_"));
    let keys = lab.result_keys(&done);
    assert_eq!(keys.len(), 3);
    // Picture and sound are the source's own files.
    let ids = c.asset_ids();
    assert!(source.asset_ids().iter().all(|i| ids.contains(i)));

    lab.refuses(
        &done.dir,
        &set(Some("de"), false),
        keys.clone(),
        "already has fr",
    );
    let remove = |l: Option<&str>| EditOptions {
        subtitles: SubtitleEdit::Remove {
            language: l.map(str::to_string),
        },
        ..EditOptions::default()
    };
    lab.refuses(&done.dir, &remove(Some("de")), keys.clone(), "not de");
    let (_, c) = lab.edit(&done.dir, "removed", &remove(Some("fr")), keys);
    c.is_exactly(&source, 0..288);
    assert!(c.cpl.reels.iter().all(|r| r.subtitle.is_none()));
    assert!(c.cpl.content_title.contains("_EN-XX_"));
}

#[test]
fn three_d_keeps_both_eyes() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![36, 36],
        stereo: true,
        encrypted: true,
        ..Fixture::default()
    });
    let keys = lab.keys(&b);
    let source = Content::read(&b.dir, &[], &keys);
    assert_ne!(source.pictures[0][0], source.pictures[0][1]);
    let opts = EditOptions {
        encryption: Encryption::Decrypt,
        trim_start: 6,
        join: vec![(1, 2)],
        ..EditOptions::default()
    };
    let (done, c) = lab.edit(&b.dir, "joined", &opts, keys);
    c.is_exactly(&source, 6..72);
    let opts = EditOptions {
        picture: Some(PictureEdit {
            bandwidth_mbps: Some(100),
            ..PictureEdit::default()
        }),
        ..EditOptions::default()
    };
    let (again, r) = lab.edit(&done.dir, "again", &opts, vec![]);
    assert_eq!(again.encoded, 132);
    for eye in 0..2 {
        let q = psnr(&decode(&r.pictures[9][eye]), &decode(&c.pictures[9][eye]));
        assert!(q >= 45.0, "eye {eye}: {q:.1} dB");
    }
}

#[test]
fn interop_edits() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        standard: Standard::Interop,
        reels: vec![120, 168],
        subtitles: SUBS.to_vec(),
        ..Fixture::default()
    });
    let source = Content::read(&b.dir, &[], &[]);
    // (The first subtitle must stay at 4 s or later.)
    let trim = EditOptions {
        trim_start: 4,
        ..EditOptions::default()
    };
    let (_, c) = lab.edit(&b.dir, "trimmed", &trim, vec![]);
    c.is_exactly(&source, 4..288);
    assert_eq!(c.subtitles[0], (96, 114, "one".into()));
    let join = EditOptions {
        join: vec![(1, 2)],
        ..EditOptions::default()
    };
    let (_, c) = lab.edit(&b.dir, "joined", &join, vec![]);
    c.is_exactly(&source, 0..288);
    assert_eq!(c.subtitles, source.subtitles);
    let encrypt = EditOptions {
        encryption: Encryption::Encrypt,
        ..EditOptions::default()
    };
    lab.refuses(&b.dir, &encrypt, vec![], "Interop subtitles");
    let no_subs = EditOptions {
        subtitles: SubtitleEdit::Remove { language: None },
        ..encrypt
    };
    let (_, c) = lab.edit(&b.dir, "encrypted", &no_subs, vec![]);
    c.is_exactly(&source, 0..288);
}

#[test]
fn version_files_keep_their_references_or_flatten() {
    let lab = Lab::new();
    let ov = lab.build(&Fixture {
        reels: vec![48, 60],
        ..Fixture::default()
    });
    let vf = lab.path("vf");
    build_vf(&vf, &ov, &lab.signer).unwrap();
    let references = vec![ov.dir.clone()];
    let source = Content::read(&vf, &references, &[]);

    // A trim of the VF is still a VF.
    let trim = EditOptions {
        trim_end: 10,
        references: references.clone(),
        ..EditOptions::default()
    };
    let done = lab.try_edit(&vf, "trimmed", &trim, vec![]).unwrap();
    assert!(done.report.as_ref().unwrap().is_ok(), "{:#?}", done.report);
    Content::read(&done.dir, &references, &[]).is_exactly(&source, 0..98);
    assert_eq!(Dcp::open(&done.dir).unwrap().pkls[0].pkl.assets.len(), 3);

    let split = EditOptions {
        split_at: vec![24],
        references: references.clone(),
        ..EditOptions::default()
    };
    lab.refuses(&vf, &split, vec![], "flatten");
    let flat = EditOptions {
        flatten: true,
        ..split
    };
    let (_, c) = lab.edit(&vf, "flat", &flat, vec![]);
    assert_eq!(c.reels(), [24, 24, 60]);
    Content::read(&lab.path("flat"), &[], &[]).is_exactly(&source, 0..108);
    assert!(
        c.cpl.content_title.ends_with("_OV"),
        "{}",
        c.cpl.content_title
    );
}

#[test]
fn edits_merge_and_describe_themselves() {
    let lab = Lab::new();
    let b = lab.build(&Fixture {
        reels: vec![48, 48],
        ..Fixture::default()
    });
    let source = Content::read(&b.dir, &[], &[]);
    let split = EditOptions {
        split_at: vec![24],
        trim_end: 12,
        ..EditOptions::default()
    };
    let lines = describe_edit(&b.dir, 0, &split, &lab.context(vec![])).unwrap();
    assert_eq!(lines[0], "84 frames in 3 reel(s), from 96 frames in 2");
    assert_eq!(lines[1], "picture: 1 track file(s) kept, 2 written");
    lab.edit(&b.dir, "split", &split, vec![]);
    let merged = kdcp_pipeline::merge::merge_dcps(
        &[(lab.path("split"), 0), (b.dir.clone(), 0)],
        &lab.path("merged"),
        &kdcp_pipeline::merge::MergeOptions {
            verify: true,
            ..Default::default()
        },
        Some(&lab.signer),
    )
    .unwrap();
    assert!(merged.report.unwrap().is_ok());
    let m = Content::read(&merged.dir, &[], &[]);
    assert!(m.pictures[..84] == source.pictures[..84]);
    assert!(m.pictures[84..] == source.pictures[..]);
}

#[test]
fn an_existing_output_is_only_replaced_on_success() {
    let lab = Lab::new();
    let b = lab.build(&Fixture::default());
    let title = |t: &str| EditOptions {
        title: Some(t.into()),
        ..EditOptions::default()
    };
    lab.edit(&b.dir, "out", &title("First"), vec![]);
    let e = lab
        .try_edit(&b.dir, "out", &title("Second"), vec![])
        .unwrap_err();
    assert!(e.to_string().contains("isn't empty"), "{e}");
    let e = lab
        .try_edit(&b.dir, "source", &title("Same"), vec![])
        .unwrap_err();
    assert!(e.to_string().contains("different folder"), "{e}");
    let force = |o: &EditOptions| {
        let ctx = EditContext {
            overwrite: true,
            ..lab.context(vec![])
        };
        edit_dcp(&b.dir, 0, &lab.path("out"), o, &ctx)
    };
    let bad = EditOptions {
        trim_start: 40,
        ..EditOptions::default()
    };
    assert!(force(&bad).is_err());
    let now = |d: &Path| Dcp::open(d).unwrap().cpls[0].cpl.content_title.clone();
    assert_eq!(now(&lab.path("out")), "First");
    let done = force(&title("Second")).unwrap();
    assert_eq!(now(&done.dir), "Second");
    accept(&done);
}
