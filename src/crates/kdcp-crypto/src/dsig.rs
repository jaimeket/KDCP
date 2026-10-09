//! Enveloped XML signatures (W3C XMLDSig) as used by CPLs and PKLs (SMPTE ST 429-7/8 and the
//! ST 430-3 ETM profile): one `Reference URI=""` with the enveloped-signature transform,
//! RSA PKCS#1 v1.5, and the signer's whole chain in `KeyInfo`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use roxmltree::Node;
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::signature::Verifier;
use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::c14n::{canonicalize, canonicalize_without_comments};
use crate::cert::{Certificate, CertificateChain, Signer};
use crate::{Error, Result};

pub const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
const C14N: &str = "http://www.w3.org/TR/2001/REC-xml-c14n-20010315";
const C14N_WITH_COMMENTS: &str = "http://www.w3.org/TR/2001/REC-xml-c14n-20010315#WithComments";
const DIGEST_SHA1: &str = "http://www.w3.org/2000/09/xmldsig#sha1";
const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";

/// Signature algorithm: SMPTE DCPs use RSA-SHA256, Interop uses RSA-SHA1.
///
/// The reference *digest* is SHA-1 in both cases, as libdcp writes and ClairMeta requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Sha256,
    Sha1,
}

impl Algorithm {
    fn signature_uri(self) -> &'static str {
        match self {
            Algorithm::Sha256 => "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
            Algorithm::Sha1 => "http://www.w3.org/2000/09/xmldsig#rsa-sha1",
        }
    }
    fn digest_uri(self) -> &'static str {
        match self {
            Algorithm::Sha256 => "http://www.w3.org/2001/04/xmlenc#sha256",
            Algorithm::Sha1 => "http://www.w3.org/2000/09/xmldsig#sha1",
        }
    }
    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Algorithm::Sha256 => Sha256::digest(data).to_vec(),
            Algorithm::Sha1 => Sha1::digest(data).to_vec(),
        }
    }
}

const DIGEST_MARK: &str = "@@KDCP_DIGEST@@";
const SIGNATURE_MARK: &str = "@@KDCP_SIGNATURE@@";

/// Signs `xml` by inserting a `<dsig:Signature>` as the last child of the root element.
///
/// Uses plain C14N, a SHA-1 reference digest and the given RSA signature algorithm.
///
/// Everything else in the document (including the CPL/PKL `<Signer>` element, which the
/// caller writes) is covered by the signature.
pub fn sign_enveloped(xml: &str, signer: &Signer, algorithm: Algorithm) -> Result<String> {
    let close = xml
        .rfind("</")
        .ok_or_else(|| Error::Xml("no root end tag".into()))?;
    let mut key_info = String::new();
    for cert in &signer.chain.0 {
        key_info.push_str(&format!(
            "      <dsig:X509Data>\n        <dsig:X509IssuerSerial>\n          <dsig:X509IssuerName>{}</dsig:X509IssuerName>\n          <dsig:X509SerialNumber>{}</dsig:X509SerialNumber>\n        </dsig:X509IssuerSerial>\n        <dsig:X509Certificate>{}</dsig:X509Certificate>\n      </dsig:X509Data>\n",
            escape(&cert.issuer()),
            cert.serial_decimal(),
            wrap64(&cert.to_base64()),
        ));
    }
    let signature = format!(
        "  <dsig:Signature xmlns:dsig=\"{DSIG_NS}\">\n    <dsig:SignedInfo>\n      <dsig:CanonicalizationMethod Algorithm=\"{C14N}\"/>\n      <dsig:SignatureMethod Algorithm=\"{}\"/>\n      <dsig:Reference URI=\"\">\n        <dsig:Transforms>\n          <dsig:Transform Algorithm=\"{ENVELOPED}\"/>\n        </dsig:Transforms>\n        <dsig:DigestMethod Algorithm=\"{}\"/>\n        <dsig:DigestValue>{DIGEST_MARK}</dsig:DigestValue>\n      </dsig:Reference>\n    </dsig:SignedInfo>\n    <dsig:SignatureValue>{SIGNATURE_MARK}</dsig:SignatureValue>\n    <dsig:KeyInfo>\n{key_info}    </dsig:KeyInfo>\n  </dsig:Signature>\n",
        algorithm.signature_uri(),
        DIGEST_SHA1,
    );
    let mut doc = String::with_capacity(xml.len() + signature.len());
    doc.push_str(xml[..close].trim_end());
    doc.push('\n');
    doc.push_str(&signature);
    doc.push_str(&xml[close..]);

    // Reference digest: the document without the Signature element.
    let digest = Algorithm::Sha1.digest(&canonicalize_without_comments(
        &doc,
        None,
        Some(&is_signature),
    )?);
    let doc = doc.replacen(DIGEST_MARK, &B64.encode(digest), 1);

    // Signature over the canonical SignedInfo (with its inherited namespaces).
    let signed_info = canonicalize_without_comments(&doc, Some(&is_signed_info), None)?;
    let value = match algorithm {
        Algorithm::Sha256 => signer.key.sign_sha256(&signed_info),
        Algorithm::Sha1 => signer.key.sign_sha1(&signed_info),
    };
    Ok(doc.replacen(SIGNATURE_MARK, &wrap64(&B64.encode(value)), 1))
}

/// Signs the elements whose `Id` attribute is in `ids` (KDM style: `Reference URI="#Id"`, one
/// per element, no enveloped transform). The signature is the last child of the root.
pub fn sign_ids(xml: &str, signer: &Signer, ids: &[&str]) -> Result<String> {
    let close = xml
        .rfind("</")
        .ok_or_else(|| Error::Xml("no root end tag".into()))?;
    let mut key_info = String::new();
    for cert in &signer.chain.0 {
        key_info.push_str(&format!(
            "      <dsig:X509Data>\n        <dsig:X509IssuerSerial>\n          <dsig:X509IssuerName>{}</dsig:X509IssuerName>\n          <dsig:X509SerialNumber>{}</dsig:X509SerialNumber>\n        </dsig:X509IssuerSerial>\n        <dsig:X509Certificate>{}</dsig:X509Certificate>\n      </dsig:X509Data>\n",
            escape(&cert.issuer()),
            cert.serial_decimal(),
            wrap64(&cert.to_base64()),
        ));
    }
    let mut references = String::new();
    for (i, id) in ids.iter().enumerate() {
        references.push_str(&format!(
            "      <dsig:Reference URI=\"#{id}\">\n        <dsig:DigestMethod Algorithm=\"{DIGEST_SHA1}\"/>\n        <dsig:DigestValue>@@KDCP_DIGEST{i}@@</dsig:DigestValue>\n      </dsig:Reference>\n"
        ));
    }
    let signature = format!(
        "  <dsig:Signature xmlns:dsig=\"{DSIG_NS}\">\n    <dsig:SignedInfo>\n      <dsig:CanonicalizationMethod Algorithm=\"{C14N}\"/>\n      <dsig:SignatureMethod Algorithm=\"{}\"/>\n{references}    </dsig:SignedInfo>\n    <dsig:SignatureValue>{SIGNATURE_MARK}</dsig:SignatureValue>\n    <dsig:KeyInfo>\n{key_info}    </dsig:KeyInfo>\n  </dsig:Signature>\n",
        Algorithm::Sha256.signature_uri(),
    );
    let mut doc = String::with_capacity(xml.len() + signature.len());
    doc.push_str(xml[..close].trim_end());
    doc.push('\n');
    doc.push_str(&signature);
    doc.push_str(&xml[close..]);

    for (i, id) in ids.iter().enumerate() {
        let start = {
            let parsed = roxmltree::Document::parse(&doc).map_err(|e| Error::Xml(e.to_string()))?;
            element_by_id(&parsed, id)
                .ok_or_else(|| Error::Xml(format!("no element with Id {id}")))?
                .range()
                .start
        };
        let digest = Algorithm::Sha1.digest(&canonicalize_without_comments(
            &doc,
            Some(&move |n: Node| n.is_element() && n.range().start == start),
            None,
        )?);
        doc = doc.replacen(&format!("@@KDCP_DIGEST{i}@@"), &B64.encode(digest), 1);
    }
    let signed_info = canonicalize_without_comments(&doc, Some(&is_signed_info), None)?;
    let value = signer.key.sign_sha256(&signed_info);
    Ok(doc.replacen(SIGNATURE_MARK, &wrap64(&B64.encode(value)), 1))
}

fn element_by_id<'a, 'i>(doc: &'a roxmltree::Document<'i>, id: &str) -> Option<Node<'a, 'i>> {
    doc.descendants()
        .find(|n| n.is_element() && n.attribute("Id") == Some(id))
}

/// Verifies an enveloped signature and the certificate chain in its `KeyInfo`.
/// Returns the chain (leaf first) on success.
///
/// Accepts the CPL/PKL form (`Reference URI=""`) and the KDM form (one `URI="#Id"` reference
/// per signed element).
pub fn verify_enveloped(xml: &str) -> Result<CertificateChain> {
    let bad = |m: &str| Error::BadSignature(m.to_string());
    let doc = roxmltree::Document::parse(xml).map_err(|e| Error::Xml(e.to_string()))?;
    let sig = doc
        .root_element()
        .children()
        .rfind(|n| is_signature(*n))
        .ok_or_else(|| bad("no Signature element"))?;
    let algorithm_of = |n: Option<Node>| {
        n.and_then(|n| n.attribute("Algorithm"))
            .unwrap_or_default()
            .to_string()
    };

    let with_comments = match algorithm_of(find(sig, "CanonicalizationMethod")).as_str() {
        C14N => false,
        C14N_WITH_COMMENTS => true,
        other => return Err(bad(&format!("unsupported canonicalization method {other}"))),
    };
    let c14n = |apex: Option<&dyn Fn(Node) -> bool>, exclude: Option<&dyn Fn(Node) -> bool>| {
        if with_comments {
            canonicalize(xml, apex, exclude)
        } else {
            canonicalize_without_comments(xml, apex, exclude)
        }
    };
    let signature_method = algorithm_of(find(sig, "SignatureMethod"));
    let algorithm = match signature_method.as_str() {
        m if m == Algorithm::Sha256.signature_uri() => Algorithm::Sha256,
        m if m == Algorithm::Sha1.signature_uri() => Algorithm::Sha1,
        other => return Err(bad(&format!("unsupported signature method {other}"))),
    };
    let signed_info_node = find(sig, "SignedInfo").ok_or_else(|| bad("no SignedInfo"))?;
    let references: Vec<Node> = signed_info_node
        .children()
        .filter(|n| {
            n.is_element()
                && n.tag_name().namespace() == Some(DSIG_NS)
                && n.tag_name().name() == "Reference"
        })
        .collect();
    if references.is_empty() {
        return Err(bad("no Reference"));
    }
    let sig_pos = sig.range().start;
    for reference in references {
        let digest_alg = match algorithm_of(find(reference, "DigestMethod")).as_str() {
            m if m == Algorithm::Sha256.digest_uri() => Algorithm::Sha256,
            m if m == Algorithm::Sha1.digest_uri() => Algorithm::Sha1,
            other => return Err(bad(&format!("unsupported digest method {other}"))),
        };
        let stated = decode_b64(
            find(reference, "DigestValue")
                .and_then(|n| n.text())
                .unwrap_or_default(),
        )?;
        let uri = reference.attribute("URI").unwrap_or_default();
        let actual = if uri.is_empty() {
            // Exclude exactly this Signature element (by position) from the digest. The
            // reference itself always excludes comments (a same-document URI="" reference).
            let this_signature = move |n: Node| is_signature(n) && n.range().start == sig_pos;
            canonicalize_without_comments(xml, None, Some(&this_signature))?
        } else if let Some(id) = uri.strip_prefix('#') {
            let start = element_by_id(&doc, id)
                .ok_or_else(|| bad(&format!("reference to missing element #{id}")))?
                .range()
                .start;
            canonicalize_without_comments(
                xml,
                Some(&move |n: Node| n.is_element() && n.range().start == start),
                None,
            )?
        } else {
            return Err(bad(&format!("unsupported reference {uri}")));
        };
        if digest_alg.digest(&actual) != stated {
            return Err(bad(
                "digest mismatch: the document was changed after signing",
            ));
        }
    }

    let certs = sig
        .descendants()
        .filter(|n| {
            n.tag_name().namespace() == Some(DSIG_NS) && n.tag_name().name() == "X509Certificate"
        })
        .map(|n| {
            decode_b64(n.text().unwrap_or_default()).and_then(|der| Certificate::from_der(&der))
        })
        .collect::<Result<Vec<_>>>()?;
    if certs.is_empty() {
        return Err(bad("no certificates in KeyInfo"));
    }
    let chain =
        CertificateChain::from_pem(&certs.iter().map(Certificate::to_pem).collect::<String>())?;
    chain.validate()?;

    let signed_info = c14n(
        Some(&move |n: Node| is_signed_info(n) && n.range().start > sig_pos),
        None,
    )?;
    let value = decode_b64(
        find(sig, "SignatureValue")
            .and_then(|n| n.text())
            .unwrap_or_default(),
    )?;
    let signature = Signature::try_from(value.as_slice()).map_err(|e| bad(&e.to_string()))?;
    let key = chain.leaf().public_key()?;
    let ok = match algorithm {
        Algorithm::Sha256 => VerifyingKey::<Sha256>::new(key)
            .verify(&signed_info, &signature)
            .is_ok(),
        Algorithm::Sha1 => VerifyingKey::<Sha1>::new(key)
            .verify(&signed_info, &signature)
            .is_ok(),
    };
    if !ok {
        return Err(bad("RSA signature does not match the leaf certificate"));
    }
    Ok(chain)
}

/// First descendant `dsig:<name>` element of `parent`.
fn find<'a, 'i>(parent: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    parent.descendants().find(|n| {
        n.is_element() && n.tag_name().namespace() == Some(DSIG_NS) && n.tag_name().name() == name
    })
}

fn is_signature(n: Node) -> bool {
    n.is_element()
        && n.tag_name().namespace() == Some(DSIG_NS)
        && n.tag_name().name() == "Signature"
}

fn is_signed_info(n: Node) -> bool {
    n.is_element()
        && n.tag_name().namespace() == Some(DSIG_NS)
        && n.tag_name().name() == "SignedInfo"
}

fn decode_b64(text: &str) -> Result<Vec<u8>> {
    let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    B64.decode(clean)
        .map_err(|e| Error::BadSignature(format!("base64: {e}")))
}

/// Base64 broken into 64-column lines, as XMLDSig tools conventionally write it.
fn wrap64(s: &str) -> String {
    s.as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).expect("base64 is ASCII"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::{ChainSpec, generate_chain};
    use kdcp_core::Timestamp;

    const DOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<CompositionPlaylist xmlns="http://www.smpte-ra.org/schemas/429-7/2006/CPL" xmlns:dsig="http://www.w3.org/2000/09/xmldsig#">
  <Id>urn:uuid:00000000-0000-4000-8000-000000000001</Id>
  <ContentTitleText>Test &amp; Title</ContentTitleText>
</CompositionPlaylist>
"#;

    #[test]
    fn sign_then_verify_and_detect_tampering() {
        let signer = generate_chain(&ChainSpec::kdcp_signer(Timestamp::from_utc(
            2026, 1, 1, 0, 0, 0,
        )))
        .unwrap();
        for alg in [Algorithm::Sha256, Algorithm::Sha1] {
            let signed = sign_enveloped(DOC, &signer, alg).unwrap();
            let chain = verify_enveloped(&signed).unwrap();
            assert_eq!(chain.leaf(), signer.chain.leaf());

            let tampered = signed.replace("Test &amp; Title", "Evil Title");
            assert!(matches!(
                verify_enveloped(&tampered),
                Err(Error::BadSignature(_))
            ));
        }
    }

    #[test]
    fn sign_by_id_then_verify_and_detect_tampering() {
        let signer = generate_chain(&ChainSpec::kdcp_signer(Timestamp::from_utc(
            2026, 1, 1, 0, 0, 0,
        )))
        .unwrap();
        let doc = r#"<?xml version="1.0"?>
<Msg xmlns="urn:x" xmlns:dsig="http://www.w3.org/2000/09/xmldsig#">
  <Public Id="ID_Public"><A>one</A></Public>
  <Private Id="ID_Private"><B>two</B></Private>
</Msg>
"#;
        let signed = sign_ids(doc, &signer, &["ID_Public", "ID_Private"]).unwrap();
        assert_eq!(
            verify_enveloped(&signed).unwrap().leaf(),
            signer.chain.leaf()
        );
        for (from, to) in [("<A>one</A>", "<A>uno</A>"), ("<B>two</B>", "<B>dos</B>")] {
            assert!(
                verify_enveloped(&signed.replace(from, to)).is_err(),
                "{from}"
            );
        }
    }

    #[test]
    fn oaep_round_trip() {
        let key = crate::cert::PrivateKey::generate().unwrap();
        let ct = crate::cert::encrypt_oaep(&key.public_key(), b"secret payload").unwrap();
        assert_eq!(key.decrypt_oaep(&ct).unwrap(), b"secret payload");
        let other = crate::cert::PrivateKey::generate().unwrap();
        assert!(other.decrypt_oaep(&ct).is_err());
    }
}
