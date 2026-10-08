//! kdcp-crypto output checked by xmlsec1 and OpenSSL.

use kdcp_core::Timestamp;
use kdcp_crypto::{Algorithm, ChainSpec, generate_chain, sign_enveloped};
use kdcp_testkit::{Tool, require, run_tool};

const CPL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<CompositionPlaylist xmlns="http://www.smpte-ra.org/schemas/429-7/2006/CPL" xmlns:dsig="http://www.w3.org/2000/09/xmldsig#">
  <Id>urn:uuid:00000000-0000-4000-8000-000000000001</Id>
  <ContentTitleText>KDCP signature test</ContentTitleText>
</CompositionPlaylist>
"#;

/// xmlsec1 checks the digest and RSA signature with the leaf key.
///
/// DCP `KeyInfo` puts each certificate in its own `X509Data` (with `X509IssuerSerial`), as
/// libdcp does. xmlsec1's command line can't build a chain across separate `X509Data`
/// elements, so it gets the leaf certificate directly here; chain validity is checked by
/// `openssl_accepts_the_chain` and by our own `verify_enveloped`.
#[test]
fn xmlsec1_accepts_our_signatures() {
    if require(Tool::Xmlsec1).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let signer =
        generate_chain(&ChainSpec::kdcp_signer(Timestamp::now().add_seconds(-3600))).unwrap();
    let leaf = dir.path().join("leaf.pem");
    std::fs::write(&leaf, signer.chain.leaf().to_pem()).unwrap();
    let verify = |path: &std::path::Path| {
        run_tool(
            Tool::Xmlsec1,
            &[
                "--verify",
                "--pubkey-cert-pem",
                leaf.to_str().unwrap(),
                "--lax-key-search",
                path.to_str().unwrap(),
            ],
        )
    };
    for alg in [Algorithm::Sha256, Algorithm::Sha1] {
        let signed = sign_enveloped(CPL, &signer, alg).unwrap();
        let path = dir.path().join(format!("signed-{alg:?}.xml"));
        std::fs::write(&path, &signed).unwrap();
        verify(&path).unwrap_or_else(|e| panic!("{alg:?}: {e}"));

        let tampered = dir.path().join("tampered.xml");
        std::fs::write(
            &tampered,
            signed.replace("signature test", "signature TEST"),
        )
        .unwrap();
        assert!(
            verify(&tampered).is_err(),
            "{alg:?}: tampering must be detected"
        );
    }
}

#[test]
fn openssl_accepts_the_chain() {
    let openssl = std::path::Path::new("/opt/homebrew/opt/openssl@3/bin/openssl");
    if !openssl.is_file() {
        eprintln!("skipping: Homebrew openssl@3 not found");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let signer =
        generate_chain(&ChainSpec::kdcp_signer(Timestamp::now().add_seconds(-3600))).unwrap();
    let path = |n: &str| dir.path().join(n);
    std::fs::write(path("root.pem"), signer.chain.root().to_pem()).unwrap();
    std::fs::write(path("inter.pem"), signer.chain.0[1].to_pem()).unwrap();
    std::fs::write(path("leaf.pem"), signer.chain.leaf().to_pem()).unwrap();
    let out = std::process::Command::new(openssl)
        .args(["verify", "-x509_strict", "-CAfile"])
        .arg(path("root.pem"))
        .arg("-untrusted")
        .arg(path("inter.pem"))
        .arg(path("leaf.pem"))
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("OK"), "{text}");
}
