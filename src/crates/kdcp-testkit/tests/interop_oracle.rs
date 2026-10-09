//! Interop DCPs (MXF Interop labels, Interop CPL/PKL/ASSETMAP, RSA-SHA1 signatures) checked
//! by our verifier, ClairMeta, DCP-o-matic's verifier and asdcplib.

use std::path::Path;

use kdcp_core::{FrameRate, Timestamp, Uuid};
use kdcp_crypto::{ChainSpec, Signer, generate_chain};
use kdcp_dcp::Standard;
use kdcp_dcp::verify::{Options, Severity, verify};
use kdcp_j2k::{J2kEncoder, J2kParams, OpenJpeg, Xyz12Image};
use kdcp_mxf::{Essence, PictureInfo, SoundInfo, TrackFileWriter, WriterOptions};
use kdcp_testkit::dcp::{TestDcp, build_test_dcp_as};
use kdcp_testkit::{Tool, require, run_tool};

const TITLE: &str = "KDCP-TEST_TST-1_F-185_XX-XX_20_2K_20261009_KET_IOP_OV";

fn signer() -> Signer {
    generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))
    .unwrap()
}

fn build(dir: &Path, encrypt: bool, signer: Option<&Signer>) {
    let spec = TestDcp {
        encoder: &OpenJpeg,
        frames: 24,
        encrypt,
        signer,
        title: TITLE.into(),
    };
    build_test_dcp_as(dir, &spec, Standard::Interop).unwrap();
}

#[test]
fn layout_and_namespaces_are_interop() {
    let dir = tempfile::tempdir().unwrap();
    build(dir.path(), false, Some(&signer()));
    assert!(dir.path().join("ASSETMAP").is_file());
    assert!(dir.path().join("VOLINDEX").is_file());
    assert!(!dir.path().join("ASSETMAP.xml").exists());
    let read = |prefix: &str| {
        let p = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
            .unwrap();
        std::fs::read_to_string(p).unwrap()
    };
    let cpl = read("cpl_");
    assert!(cpl.contains("PROTO-ASDCP-CPL-20040511#"));
    assert!(cpl.contains("rsa-sha1"), "{cpl}");
    assert!(!cpl.contains("CompositionMetadataAsset"));
    assert!(cpl.contains("<ScreenAspectRatio>1.85</ScreenAspectRatio>"));
    let pkl = read("pkl_");
    assert!(pkl.contains("PROTO-ASDCP-PKL-20040311#"));
    assert!(pkl.contains("asdcpKind=Picture") && pkl.contains("asdcpKind=Sound"));
    assert!(pkl.contains("asdcpKind=CPL"));
}

#[test]
fn our_verifier_passes_plain_and_encrypted() {
    for encrypt in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        build(dir.path(), encrypt, Some(&signer()));
        let report = verify(dir.path(), &Options::default());
        assert!(report.is_ok(), "encrypt={encrypt}: {:#?}", report.findings);
        let warnings: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .map(|f| (f.code, f.message.clone()))
            .collect();
        assert!(warnings.is_empty(), "encrypt={encrypt}: {warnings:#?}");
    }
}

#[test]
fn clairmeta_accepts_interop() {
    if require(Tool::ClairMeta).is_none() {
        return;
    }
    for encrypt in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let dcp = dir.path().join("DCP");
        build(&dcp, encrypt, Some(&signer()));
        let out = run_tool(
            Tool::ClairMeta,
            &[
                "check",
                "-type",
                "dcp",
                "-format",
                "json",
                dcp.to_str().unwrap(),
            ],
        )
        .unwrap();
        let json_start = out.find('{').expect("JSON report");
        let report: serde_json::Value = serde_json::from_str(&out[json_start..]).unwrap();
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
            "encrypt={encrypt}: {problems:#?}"
        );
    }
}

#[test]
fn dcpverify_accepts_interop() {
    if require(Tool::DcpVerify).is_none() {
        return;
    }
    for encrypt in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        build(dir.path(), encrypt, Some(&signer()));
        let out = run_tool(
            Tool::DcpVerify,
            &["-q", "--ignore-bv21-smpte", dir.path().to_str().unwrap()],
        )
        .unwrap();
        assert!(out.trim().is_empty(), "encrypt={encrypt}:\n{out}");
    }
}

fn frames(n: u32) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| {
            let mut img = Xyz12Image::new(1998, 1080);
            for (p, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
                *px = [((p as u32 % 1998 + i * 40) % 1998 * 2) as u16, 1500, 2500];
            }
            OpenJpeg
                .encode(&img, &J2kParams::cinema_2k(100, FrameRate::FPS_24))
                .unwrap()
        })
        .collect()
}

/// Our Interop MXFs are structurally identical to `asdcp-wrap` without `-L`.
#[test]
fn mxf_matches_asdcplib_interop_mode() {
    if require(Tool::AsdcpWrap).is_none() || require(Tool::Klvwalk).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let s = |p: &Path| p.to_str().unwrap().to_string();
    let asset = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
    let opts = |asset_id| WriterOptions {
        asset_id,
        interop: true,
        ..WriterOptions::default()
    };

    // Picture.
    let fr = frames(4);
    let j2c = dir.path().join("j2c");
    std::fs::create_dir(&j2c).unwrap();
    let ours = dir.path().join("p.mxf");
    let mut w = TrackFileWriter::create(
        &ours,
        Essence::Picture(PictureInfo {
            edit_rate: FrameRate::FPS_24,
        }),
        opts(asset),
    )
    .unwrap();
    for (i, f) in fr.iter().enumerate() {
        std::fs::write(j2c.join(format!("{i:06}.j2c")), f).unwrap();
        w.write_frame(f).unwrap();
    }
    w.finish().unwrap();
    let reference = dir.path().join("pref.mxf");
    run_tool(
        Tool::AsdcpWrap,
        &[
            "-p",
            "24",
            "-a",
            &asset.to_string(),
            &s(&j2c),
            &s(&reference),
        ],
    )
    .unwrap();
    compare(&reference, &ours);

    // Sound (plain 5.1 PCM; no channel assignment label).
    let wav = dir.path().join("a.wav");
    let samples = 2000usize;
    let block = |f: usize| -> Vec<u8> {
        (0..samples * 6 * 3)
            .map(|i| ((i + f) % 251) as u8)
            .collect()
    };
    let mut data = Vec::new();
    for f in 0..4 {
        data.extend(block(f));
    }
    std::fs::write(&wav, wav_file(&data, 6)).unwrap();
    let ours = dir.path().join("s.mxf");
    let mut w = TrackFileWriter::create(
        &ours,
        Essence::Sound(SoundInfo {
            edit_rate: FrameRate::FPS_24,
            sample_rate: 48_000,
            channels: 6,
            channel_assignment: None,
            mca: None,
        }),
        opts(asset),
    )
    .unwrap();
    for f in 0..4 {
        w.write_frame(&block(f)).unwrap();
    }
    w.finish().unwrap();
    let reference = dir.path().join("sref.mxf");
    run_tool(
        Tool::AsdcpWrap,
        &[
            "-p",
            "24",
            "-a",
            &asset.to_string(),
            &s(&wav),
            &s(&reference),
        ],
    )
    .unwrap();
    compare(&reference, &ours);
}

fn compare(reference: &Path, ours: &Path) {
    assert_eq!(
        std::fs::metadata(ours).unwrap().len(),
        std::fs::metadata(reference).unwrap().len(),
        "{}: same file size as asdcplib",
        ours.display()
    );
    let walk =
        |p: &Path| normalise(&run_tool(Tool::Klvwalk, &["-r", p.to_str().unwrap()]).unwrap());
    assert_eq!(walk(reference), walk(ours), "{}", ours.display());
}

fn normalise(dump: &str) -> Vec<String> {
    let volatile = [
        "InstanceUID",
        "Date",
        "PackageUID",
        "Company",
        "Product",
        "Version",
        "ThisGeneration",
        "Identification)",
    ];
    dump.lines()
        .filter(|l| {
            let t = l.trim();
            !(t.len() == 36 && t.matches('-').count() == 4)
                && !volatile.iter().any(|v| l.contains(v))
        })
        .map(|l| match l.split_once(" = ") {
            Some((k, v)) if v.len() == 36 && v.contains('-') => format!("{k} = <uuid>"),
            _ => l.to_string(),
        })
        .collect()
}

fn wav_file(data: &[u8], channels: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(b"RIFF");
    v.extend((36 + data.len() as u32).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(channels.to_le_bytes());
    v.extend(48_000u32.to_le_bytes());
    v.extend((48_000 * channels as u32 * 3).to_le_bytes());
    v.extend((channels * 3).to_le_bytes());
    v.extend(24u16.to_le_bytes());
    v.extend(b"data");
    v.extend((data.len() as u32).to_le_bytes());
    v.extend(data);
    v
}
