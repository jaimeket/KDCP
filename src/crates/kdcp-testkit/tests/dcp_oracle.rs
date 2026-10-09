//! Phase 2 acceptance: complete DCPs checked by our verifier and by ClairMeta.

use std::path::Path;

use kdcp_core::Timestamp;
use kdcp_crypto::{ChainSpec, Signer, generate_chain};
use kdcp_dcp::verify::{Options, Severity, verify};
use kdcp_testkit::dcp::{TestDcp, build_test_dcp};
use kdcp_testkit::{Tool, require, run_tool};

fn signer() -> Signer {
    generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))
    .unwrap()
}

const TITLE: &str = "KDCP-TEST_TST-1_F_EN-XX_US-NR_51_2K_KET_20261008_KET_SMPTE_OV";

/// Every DCP-level oracle runs with both JPEG2000 encoders.
fn encoders() -> Vec<(&'static str, Box<dyn kdcp_j2k::J2kEncoder>)> {
    vec![
        ("openjpeg", Box::new(kdcp_j2k::OpenJpeg)),
        ("native", Box::new(kdcp_j2k::native::NativeEncoder::new())),
    ]
}

fn build(dir: &Path, encrypt: bool, signer: &Signer) {
    build_with(dir, encrypt, signer, &kdcp_j2k::OpenJpeg);
}

fn build_with(dir: &Path, encrypt: bool, signer: &Signer, encoder: &dyn kdcp_j2k::J2kEncoder) {
    let spec = TestDcp {
        encoder,
        frames: 30,
        encrypt,
        signer: Some(signer),
        title: TITLE.into(),
    };
    build_test_dcp(dir, &spec).unwrap();
}

fn codes(report: &kdcp_dcp::verify::Report, severity: Severity) -> Vec<&'static str> {
    report
        .findings
        .iter()
        .filter(|f| f.severity == severity)
        .map(|f| f.code)
        .collect()
}

#[test]
fn our_verifier_passes_plain_and_encrypted() {
    let s = signer();
    for (enc_name, enc) in encoders() {
        for encrypt in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            build_with(dir.path(), encrypt, &s, enc.as_ref());
            let report = verify(dir.path(), &Options::default());
            assert!(
                report.is_ok(),
                "{enc_name} encrypt={encrypt}: {:#?}",
                report.findings
            );
            assert_eq!(
                codes(&report, Severity::Warning),
                Vec::<&str>::new(),
                "{enc_name} encrypt={encrypt}"
            );
        }
    }
}

#[test]
fn our_verifier_enforces_bv21_text_and_hash_rules() {
    let dir = tempfile::tempdir().unwrap();
    build(dir.path(), false, &signer());
    let cpl = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("cpl_"))
        .unwrap();
    let xml = std::fs::read_to_string(&cpl).unwrap();
    assert!(
        codes(&verify(dir.path(), &Options::default()), Severity::Error).is_empty(),
        "clean to start with"
    );
    let mut edited = xml.replacen("<AnnotationText>", "<AnnotationText>x", 1);
    while let Some(a) = edited.find("<Hash>") {
        let b = edited[a..].find("</Hash>").unwrap() + a + "</Hash>".len();
        edited.replace_range(a..b, "");
    }
    std::fs::write(&cpl, edited).unwrap();
    let errors = codes(
        &verify(
            dir.path(),
            &Options {
                check_hashes: false,
                ..Options::default()
            },
        ),
        Severity::Error,
    );
    assert!(errors.contains(&"cpl-annotation-mismatch"), "{errors:?}");
    assert!(errors.contains(&"cpl-asset-no-hash"), "{errors:?}");
}

#[test]
fn our_verifier_catches_corruption_and_tampering() {
    let dir = tempfile::tempdir().unwrap();
    build(dir.path(), false, &signer());
    let find = |prefix: &str| {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
            .unwrap()
    };

    // Flip one byte inside the picture essence: the PKL hash no longer matches.
    let mxf = find("j2c_");
    let mut bytes = std::fs::read(&mxf).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    std::fs::write(&mxf, bytes).unwrap();
    assert!(
        codes(&verify(dir.path(), &Options::default()), Severity::Error).contains(&"hash-mismatch")
    );

    // Edit the CPL text: its signature breaks.
    let cpl = find("cpl_");
    let xml = std::fs::read_to_string(&cpl)
        .unwrap()
        .replace("<ContentKind>test", "<ContentKind>feature");
    std::fs::write(&cpl, xml).unwrap();
    let errors = codes(
        &verify(
            dir.path(),
            &Options {
                check_hashes: false,
                ..Options::default()
            },
        ),
        Severity::Error,
    );
    assert!(errors.contains(&"bad-signature"), "{errors:?}");
}

#[test]
fn clairmeta_reports_no_errors_or_warnings() {
    if require(Tool::ClairMeta).is_none() {
        return;
    }
    let s = signer();
    for (enc_name, enc) in encoders() {
        for encrypt in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let dcp = dir.path().join("DCP");
            build_with(&dcp, encrypt, &s, enc.as_ref());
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
                report["valid"].as_bool().unwrap(),
                "{enc_name} encrypt={encrypt}: {problems:#?}"
            );
            assert!(
                problems.is_empty(),
                "{enc_name} encrypt={encrypt}: {problems:#?}"
            );
        }
    }
}

#[test]
fn dcpverify_reports_nothing() {
    if require(Tool::DcpVerify).is_none() {
        return;
    }
    let s = signer();
    for (enc_name, enc) in encoders() {
        for encrypt in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            build_with(dir.path(), encrypt, &s, enc.as_ref());
            let out = run_tool(Tool::DcpVerify, &["-q", dir.path().to_str().unwrap()]).unwrap();
            assert!(
                out.trim().is_empty(),
                "{enc_name} encrypt={encrypt}:\n{out}"
            );
        }
    }
}
