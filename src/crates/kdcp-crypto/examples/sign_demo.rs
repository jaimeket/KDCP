//! Writes a signed test document and its root certificate: `sign_demo <out dir>`.
use kdcp_core::Timestamp;
use kdcp_crypto::{Algorithm, ChainSpec, canonicalize, generate_chain, sign_enveloped};

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("out dir"));
    let doc = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CompositionPlaylist xmlns=\"http://www.smpte-ra.org/schemas/429-7/2006/CPL\" xmlns:dsig=\"http://www.w3.org/2000/09/xmldsig#\">\n  <Id>urn:uuid:00000000-0000-4000-8000-000000000001</Id>\n</CompositionPlaylist>\n";
    let signer =
        generate_chain(&ChainSpec::kdcp_signer(Timestamp::now().add_seconds(-3600))).unwrap();
    let signed = sign_enveloped(doc, &signer, Algorithm::Sha256).unwrap();
    std::fs::write(dir.join("signed.xml"), &signed).unwrap();
    std::fs::write(dir.join("root.pem"), signer.chain.root().to_pem()).unwrap();
    let si = canonicalize(
        &signed,
        Some(&|n: roxmltree::Node| n.tag_name().name() == "SignedInfo"),
        None,
    )
    .unwrap();
    std::fs::write(dir.join("signedinfo.c14n"), si).unwrap();
}
