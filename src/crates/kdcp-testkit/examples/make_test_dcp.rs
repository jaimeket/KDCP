//! Writes a signed 2K test DCP: `cargo run --release -p kdcp-testkit --example make_test_dcp -- <dir> [frames] [--encrypt] [--openjpeg]`.
//! The native encoder is the default; `--openjpeg` uses OpenJPEG instead.
use kdcp_core::Timestamp;
use kdcp_crypto::{ChainSpec, generate_chain};
use kdcp_testkit::dcp::{TestDcp, build_test_dcp};

/// An ISDCF-conformant content title for the test package.
fn isdcf_title() -> String {
    let (y, m, d, ..) = Timestamp::now().to_utc();
    kdcp_dcp::naming::IsdcfName {
        title: "KDCP Test".into(),
        content_type: "TST".into(),
        version: 1,
        modifiers: vec![],
        aspect: "F".into(),
        image_aspect: None,
        audio_language: "EN".into(),
        subtitle_language: "XX".into(),
        territory: "US".into(),
        rating: Some("NR".into()),
        audio: "51".into(),
        audio_extras: vec![],
        resolution: "2K".into(),
        studio: "KET".into(),
        date: format!("{y:04}{m:02}{d:02}"),
        facility: "KET".into(),
        standard: "SMPTE".into(),
        package: "OV".into(),
    }
    .build()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::path::PathBuf::from(
        args.first()
            .expect("usage: make_test_dcp <dir> [frames] [--encrypt] [--openjpeg]"),
    );
    let frames = args.get(1).and_then(|f| f.parse().ok()).unwrap_or(48);
    let encrypt = args.iter().any(|a| a == "--encrypt");
    let kind = if args.iter().any(|a| a == "--openjpeg") {
        kdcp_j2k::EncoderKind::OpenJpeg
    } else {
        kdcp_j2k::EncoderKind::default()
    };
    let encoder = kind.create();
    let encoder = encoder.as_ref();
    let signer = generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))?;
    let built = build_test_dcp(
        &dir,
        &TestDcp {
            encoder,
            frames,
            encrypt,
            signer: Some(&signer),
            title: isdcf_title(),
        },
    )?;
    std::fs::write(dir.join("../signer-chain.pem"), signer.chain.to_pem())?;
    eprintln!("CPL {} written to {}", built.cpl_id, dir.display());
    for k in &built.keys {
        eprintln!("key {} (keep secret in real use)", k.id);
    }
    Ok(())
}
