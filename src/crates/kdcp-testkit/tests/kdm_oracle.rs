//! kdcp-kdm output checked by OpenSSL (OAEP key payloads) and xmlsec1 (the by-ID signature).

use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{ChainSpec, generate_chain};
use kdcp_kdm::{KdmKey, KdmRequest, build};
use kdcp_testkit::{Tool, require, run_tool};

fn kdm() -> (String, kdcp_crypto::Signer, kdcp_crypto::Signer, Uuid) {
    let from = Timestamp::now().add_seconds(-3600);
    let signer = generate_chain(&ChainSpec::kdcp_signer(from)).unwrap();
    let player = generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap();
    let cpl = Uuid::new_v4();
    let keys = [KdmKey {
        key_type: "MDIK".into(),
        key_id: Uuid::new_v4(),
        key: *b"0123456789abcdef",
    }];
    let xml = build(
        &KdmRequest {
            cpl_id: cpl,
            content_title: "Oracle",
            annotation: None,
            keys: &keys,
            recipient: player.chain.leaf(),
            not_valid_before: from,
            not_valid_after: from.add_seconds(86_400 * 30),
            issue_date: from,
            content_authenticator: None,
            disable_forensic_picture: false,
            disable_forensic_audio: false,
        },
        &signer,
    )
    .unwrap();
    (xml, signer, player, cpl)
}

#[test]
fn openssl_decrypts_the_key_payload() {
    let openssl = std::path::Path::new("/opt/homebrew/opt/openssl@3/bin/openssl");
    if !openssl.is_file() {
        eprintln!("skipping: Homebrew openssl@3 not found");
        return;
    }
    let (xml, signer, player, cpl) = kdm();
    let dir = tempfile::tempdir().unwrap();
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let b64: String = doc
        .descendants()
        .find(|n| n.tag_name().name() == "CipherValue")
        .and_then(|n| n.text())
        .unwrap()
        .split_whitespace()
        .collect();
    let ct = dir.path().join("ct.b64");
    std::fs::write(&ct, b64).unwrap();
    let key = dir.path().join("key.pem");
    std::fs::write(&key, player.key.to_pem()).unwrap();
    let raw = dir.path().join("ct.bin");
    assert!(
        std::process::Command::new(openssl)
            .args(["base64", "-d", "-A", "-in"])
            .arg(&ct)
            .arg("-out")
            .arg(&raw)
            .status()
            .unwrap()
            .success()
    );
    let out = std::process::Command::new(openssl)
        .args(["pkeyutl", "-decrypt", "-inkey"])
        .arg(&key)
        .args([
            "-pkeyopt",
            "rsa_padding_mode:oaep",
            "-pkeyopt",
            "rsa_oaep_md:sha1",
            "-pkeyopt",
            "rsa_mgf1_md:sha1",
            "-in",
        ])
        .arg(&raw)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let p = out.stdout;
    assert_eq!(p.len(), 138);
    assert_eq!(
        &p[..16],
        &[
            0xf1, 0xdc, 0x12, 0x44, 0x60, 0x16, 0x9a, 0x0e, 0x85, 0xbc, 0x30, 0x06, 0x42, 0xf8,
            0x66, 0xab
        ]
    );
    use base64::Engine;
    let thumb = base64::engine::general_purpose::STANDARD
        .decode(signer.chain.leaf().thumbprint())
        .unwrap();
    assert_eq!(&p[16..36], &thumb[..]);
    assert_eq!(&p[36..52], cpl.as_bytes());
    assert_eq!(&p[52..56], b"MDIK");
    assert_eq!(&p[122..138], b"0123456789abcdef");
    assert!(std::str::from_utf8(&p[72..97]).unwrap().ends_with("+00:00"));
}

#[test]
fn xmlsec1_verifies_the_by_id_signature() {
    if require(Tool::Xmlsec1).is_none() {
        return;
    }
    let (xml, signer, ..) = kdm();
    let dir = tempfile::tempdir().unwrap();
    let leaf = dir.path().join("leaf.pem");
    std::fs::write(&leaf, signer.chain.leaf().to_pem()).unwrap();
    let verify = |doc: &str| {
        let path = dir.path().join("kdm.xml");
        std::fs::write(&path, doc).unwrap();
        run_tool(
            Tool::Xmlsec1,
            &[
                "--verify",
                "--id-attr:Id",
                "AuthenticatedPublic",
                "--id-attr:Id",
                "AuthenticatedPrivate",
                "--pubkey-cert-pem",
                leaf.to_str().unwrap(),
                "--lax-key-search",
                path.to_str().unwrap(),
            ],
        )
    };
    verify(&xml).unwrap();
    assert!(verify(&xml.replace("Oracle", "Oracl3")).is_err());
}
