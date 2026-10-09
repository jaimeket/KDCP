//! D-Cinema certificates (SMPTE ST 430-2): RSA-2048 / SHA-256 chains with role-tagged
//! common names and a public-key `dnQualifier`.

use std::str::FromStr;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use der::asn1::{PrintableStringRef, SetOfVec};
use der::pem::LineEnding;
use der::referenced::OwnedToRef;
use der::{Decode, DecodePem, Encode, EncodePem};
use kdcp_core::Timestamp;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey};
use rsa::{RsaPrivateKey, RsaPublicKey};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use spki::{SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
use x509_cert::Certificate as X509;
use x509_cert::attr::AttributeTypeAndValue;
use x509_cert::builder::profile::BuilderProfile;
use x509_cert::builder::{Builder, CertificateBuilder};
use x509_cert::certificate::TbsCertificate;
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, KeyUsage, KeyUsages, SubjectKeyIdentifier,
};
use x509_cert::ext::{Extension, ToExtension};
use x509_cert::name::{Name, RelativeDistinguishedName};
use x509_cert::serial_number::SerialNumber;
use x509_cert::time::Validity;

use crate::{Error, Result};

const OID_O: &str = "2.5.4.10";
const OID_OU: &str = "2.5.4.11";
const OID_CN: &str = "2.5.4.3";
const OID_DN_QUALIFIER: &str = "2.5.4.46";

/// One X.509 certificate, kept as DER plus the parsed form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    der: Vec<u8>,
    cert: X509,
}

impl Certificate {
    pub fn from_der(der: &[u8]) -> Result<Self> {
        let cert = X509::from_der(der).map_err(|e| Error::Certificate(e.to_string()))?;
        Ok(Certificate {
            der: der.to_vec(),
            cert,
        })
    }

    pub fn from_pem(pem: &str) -> Result<Self> {
        let cert = X509::from_pem(pem).map_err(|e| Error::Certificate(e.to_string()))?;
        let der = cert
            .to_der()
            .map_err(|e| Error::Certificate(e.to_string()))?;
        Ok(Certificate { der, cert })
    }

    pub fn der(&self) -> &[u8] {
        &self.der
    }

    pub fn to_pem(&self) -> String {
        self.cert
            .to_pem(LineEnding::LF)
            .expect("re-encoding a parsed certificate")
    }

    /// Base64 of the DER, as embedded in `<dsig:X509Certificate>`.
    pub fn to_base64(&self) -> String {
        B64.encode(&self.der)
    }

    /// ST 430-2 thumbprint: base64(SHA-1(TBSCertificate DER)). KDMs reference signers by this.
    pub fn thumbprint(&self) -> String {
        let tbs = self
            .cert
            .tbs_certificate()
            .to_der()
            .expect("re-encoding TBS");
        B64.encode(Sha1::digest(tbs))
    }

    pub fn public_key(&self) -> Result<RsaPublicKey> {
        let spki = self.cert.tbs_certificate().subject_public_key_info();
        RsaPublicKey::try_from(spki.owned_to_ref()).map_err(|e| Error::Certificate(e.to_string()))
    }

    /// Serial number as a decimal string (`<dsig:X509SerialNumber>`).
    pub fn serial_decimal(&self) -> String {
        decimal(self.cert.tbs_certificate().serial_number().as_bytes())
    }

    /// Subject in the RFC 2253 form used in `<dsig:X509SubjectName>`.
    pub fn subject(&self) -> String {
        rfc2253(self.cert.tbs_certificate().subject())
    }

    /// Issuer in the RFC 2253 form used in `<dsig:X509IssuerName>`.
    pub fn issuer(&self) -> String {
        rfc2253(self.cert.tbs_certificate().issuer())
    }

    pub fn common_name(&self) -> Option<String> {
        attribute(self.cert.tbs_certificate().subject(), OID_CN)
    }

    pub fn dn_qualifier(&self) -> Option<String> {
        attribute(self.cert.tbs_certificate().subject(), OID_DN_QUALIFIER)
    }

    pub fn not_before(&self) -> std::time::SystemTime {
        self.cert
            .tbs_certificate()
            .validity()
            .not_before
            .to_system_time()
    }

    pub fn not_after(&self) -> std::time::SystemTime {
        self.cert
            .tbs_certificate()
            .validity()
            .not_after
            .to_system_time()
    }

    /// True if `issuer`'s key verifies this certificate's signature.
    pub fn is_signed_by(&self, issuer: &Certificate) -> bool {
        use rsa::pkcs1v15::{Signature, VerifyingKey};
        use rsa::signature::Verifier;
        let Ok(key) = issuer.public_key() else {
            return false;
        };
        let Ok(tbs) = self.cert.tbs_certificate().to_der() else {
            return false;
        };
        let Some(sig) = self.cert.signature().as_bytes() else {
            return false;
        };
        let Ok(sig) = Signature::try_from(sig) else {
            return false;
        };
        VerifyingKey::<Sha256>::new(key).verify(&tbs, &sig).is_ok()
    }
}

/// A certificate chain ordered leaf first, root last (the order used in DCP `KeyInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateChain(pub Vec<Certificate>);

impl CertificateChain {
    pub fn leaf(&self) -> &Certificate {
        &self.0[0]
    }

    pub fn root(&self) -> &Certificate {
        self.0.last().expect("chain is never empty")
    }

    /// Checks each certificate is signed by the next, and the root by itself.
    pub fn validate(&self) -> Result<()> {
        if self.0.is_empty() {
            return Err(Error::Certificate("empty chain".into()));
        }
        for pair in self.0.windows(2) {
            if !pair[0].is_signed_by(&pair[1]) {
                return Err(Error::Certificate(format!(
                    "{} is not signed by {}",
                    pair[0].subject(),
                    pair[1].subject()
                )));
            }
        }
        if !self.root().is_signed_by(self.root()) {
            return Err(Error::Certificate("root is not self-signed".into()));
        }
        Ok(())
    }

    /// All certificates as concatenated PEM, leaf first.
    pub fn to_pem(&self) -> String {
        self.0.iter().map(Certificate::to_pem).collect()
    }

    /// Parses concatenated PEM certificates and orders them leaf first.
    pub fn from_pem(pem: &str) -> Result<Self> {
        let mut certs = Vec::new();
        for block in pem.split_inclusive("-----END CERTIFICATE-----") {
            if block.contains("-----BEGIN CERTIFICATE-----") {
                let start = block.find("-----BEGIN").expect("checked");
                certs.push(Certificate::from_pem(&block[start..])?);
            }
        }
        if certs.is_empty() {
            return Err(Error::Certificate("no certificates in PEM".into()));
        }
        Ok(CertificateChain(order_leaf_first(certs)))
    }
}

/// Orders certificates so each one's issuer follows it.
fn order_leaf_first(mut certs: Vec<Certificate>) -> Vec<Certificate> {
    // The leaf is the certificate that issued nothing else.
    let leaf = (0..certs.len())
        .find(|&i| {
            !certs
                .iter()
                .any(|c| c.issuer() == certs[i].subject() && c != &certs[i])
        })
        .unwrap_or(0);
    let mut ordered = vec![certs.remove(leaf)];
    while let Some(next) = certs
        .iter()
        .position(|c| c.subject() == ordered.last().expect("non-empty").issuer())
    {
        ordered.push(certs.remove(next));
    }
    ordered.extend(certs);
    ordered
}

/// An RSA private key.
#[derive(Clone)]
pub struct PrivateKey(pub(crate) RsaPrivateKey);

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateKey(<redacted>)")
    }
}

impl PrivateKey {
    pub fn generate() -> Result<Self> {
        let key =
            RsaPrivateKey::new(&mut rand::rng(), 2048).map_err(|e| Error::Crypto(e.to_string()))?;
        Ok(PrivateKey(key))
    }

    pub fn to_pem(&self) -> String {
        self.0
            .to_pkcs8_pem(LineEnding::LF)
            .expect("encoding an RSA key")
            .to_string()
    }

    pub fn from_pem(pem: &str) -> Result<Self> {
        RsaPrivateKey::from_pkcs8_pem(pem)
            .map(PrivateKey)
            .map_err(|e| Error::Crypto(e.to_string()))
    }

    pub fn public_key(&self) -> RsaPublicKey {
        self.0.to_public_key()
    }

    /// RSA-OAEP (SHA-1, MGF1-SHA-1) decryption, as KDM `CipherValue`s use (ST 430-1).
    pub fn decrypt_oaep(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        self.0
            .decrypt(rsa::Oaep::<Sha1>::new(), ciphertext)
            .map_err(|e| Error::Crypto(format!("OAEP decryption failed: {e}")))
    }

    /// RSA PKCS#1 v1.5 signature with SHA-256.
    pub fn sign_sha256(&self, message: &[u8]) -> Vec<u8> {
        use rsa::signature::{SignatureEncoding, Signer};
        SigningKey::<Sha256>::new(self.0.clone())
            .sign(message)
            .to_vec()
    }

    /// RSA PKCS#1 v1.5 signature with SHA-1 (Interop only).
    pub fn sign_sha1(&self, message: &[u8]) -> Vec<u8> {
        use rsa::signature::{SignatureEncoding, Signer};
        SigningKey::<Sha1>::new(self.0.clone())
            .sign(message)
            .to_vec()
    }
}

/// RSA-OAEP (SHA-1, MGF1-SHA-1) encryption to `key`, for KDM `CipherValue`s.
pub fn encrypt_oaep(key: &RsaPublicKey, plaintext: &[u8]) -> Result<Vec<u8>> {
    key.encrypt(&mut rand::rng(), rsa::Oaep::<Sha1>::new(), plaintext)
        .map_err(|e| Error::Crypto(format!("OAEP encryption failed: {e}")))
}

/// A chain plus the leaf's private key: everything needed to sign CPLs, PKLs and KDMs.
#[derive(Clone, Debug)]
pub struct Signer {
    pub chain: CertificateChain,
    pub key: PrivateKey,
}

/// Names for a generated chain. Common names follow ST 430-2: CA certificates start with a
/// dot (no role), the leaf is `<ROLE>.<name>`.
#[derive(Clone, Debug)]
pub struct ChainSpec {
    pub organisation: String,
    pub organisational_unit: String,
    pub root_cn: String,
    pub intermediate_cn: String,
    pub leaf_cn: String,
    pub valid_from: Timestamp,
    pub valid_years: u32,
}

impl ChainSpec {
    /// KDCP's default signer chain ("CS" = content signer).
    pub fn kdcp_signer(valid_from: Timestamp) -> Self {
        ChainSpec {
            organisation: "kdcp.ketcom.co".into(),
            organisational_unit: "KDCP".into(),
            root_cn: ".kdcp.smpte-430-2.ROOT".into(),
            intermediate_cn: ".kdcp.smpte-430-2.INTERMEDIATE".into(),
            leaf_cn: "CS.kdcp.smpte-430-2.LEAF".into(),
            valid_from,
            valid_years: 10,
        }
    }

    /// The decryption chain a KDCP player presents to KDM makers (SM = security manager role).
    pub fn kdcp_decryption(valid_from: Timestamp) -> Self {
        ChainSpec {
            leaf_cn: "SM.kdcp.smpte-430-2.LEAF".into(),
            ..Self::kdcp_signer(valid_from)
        }
    }
}

/// Generates root → intermediate → leaf and returns the chain with the leaf's key.
pub fn generate_chain(spec: &ChainSpec) -> Result<Signer> {
    let root_key = PrivateKey::generate()?;
    let inter_key = PrivateKey::generate()?;
    let leaf_key = PrivateKey::generate()?;
    let name = |cn: &str, key: &PrivateKey| {
        dcp_name(
            &spec.organisation,
            &spec.organisational_unit,
            cn,
            &key.public_key(),
        )
    };

    let root_name = name(&spec.root_cn, &root_key)?;
    let inter_name = name(&spec.intermediate_cn, &inter_key)?;
    let leaf_name = name(&spec.leaf_cn, &leaf_key)?;
    let validity = validity(spec.valid_from, spec.valid_years)?;

    let root = issue(
        &root_key,
        &root_key,
        root_name.clone(),
        root_name.clone(),
        Role::Ca { path_len: Some(3) },
        1,
        validity,
        None,
    )?;
    let inter = issue(
        &inter_key,
        &root_key,
        inter_name.clone(),
        root_name,
        Role::Ca { path_len: Some(2) },
        2,
        validity,
        Some(&root),
    )?;
    let leaf = issue(
        &leaf_key,
        &inter_key,
        leaf_name,
        inter_name,
        Role::Leaf,
        3,
        validity,
        Some(&inter),
    )?;
    Ok(Signer {
        chain: CertificateChain(vec![leaf, inter, root]),
        key: leaf_key,
    })
}

enum Role {
    Ca { path_len: Option<u8> },
    Leaf,
}

struct DcpProfile {
    subject: Name,
    issuer: Name,
    role: Role,
    issuer_ski: Option<Vec<u8>>,
}

impl BuilderProfile for DcpProfile {
    fn get_issuer(&self, _subject: &Name) -> Name {
        self.issuer.clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    fn build_extensions(
        &self,
        spk: SubjectPublicKeyInfoRef<'_>,
        issuer_spk: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> x509_cert::builder::Result<Vec<Extension>> {
        let mut ext = Vec::new();
        let (ca, path_len, usage) = match self.role {
            Role::Ca { path_len } => (true, path_len, KeyUsages::KeyCertSign | KeyUsages::CRLSign),
            Role::Leaf => (
                false,
                None,
                KeyUsages::DigitalSignature | KeyUsages::KeyEncipherment,
            ),
        };
        ext.push(
            BasicConstraints {
                ca,
                path_len_constraint: path_len,
            }
            .to_extension(tbs.subject(), &ext)?,
        );
        ext.push(KeyUsage(usage).to_extension(tbs.subject(), &ext)?);
        let ski = SubjectKeyIdentifier::try_from(spk)?;
        let issuer_ski = match &self.issuer_ski {
            Some(id) => der::asn1::OctetString::new(id.clone())?,
            None => SubjectKeyIdentifier::try_from(issuer_spk)?.0,
        };
        ext.push(ski.to_extension(tbs.subject(), &ext)?);
        ext.push(
            AuthorityKeyIdentifier {
                key_identifier: Some(issuer_ski),
                ..Default::default()
            }
            .to_extension(tbs.subject(), &ext)?,
        );
        Ok(ext)
    }
}

#[allow(clippy::too_many_arguments)]
fn issue(
    subject_key: &PrivateKey,
    issuer_key: &PrivateKey,
    subject: Name,
    issuer: Name,
    role: Role,
    serial: u64,
    validity: Validity,
    issuer_cert: Option<&Certificate>,
) -> Result<Certificate> {
    let err = |e: &dyn std::fmt::Display| Error::Certificate(e.to_string());
    let spki =
        SubjectPublicKeyInfoOwned::from_key(&subject_key.public_key()).map_err(|e| err(&e))?;
    let issuer_ski = issuer_cert
        .map(|c| {
            SubjectKeyIdentifier::try_from(
                c.cert
                    .tbs_certificate()
                    .subject_public_key_info()
                    .owned_to_ref(),
            )
            .map(|s| s.0.as_bytes().to_vec())
        })
        .transpose()
        .map_err(|e| err(&e))?;
    let profile = DcpProfile {
        subject,
        issuer,
        role,
        issuer_ski,
    };
    // Serial numbers carry a random high part so re-generated chains never collide.
    let mut serial_bytes = rand::random::<[u8; 8]>().to_vec();
    serial_bytes[0] &= 0x7f;
    serial_bytes.extend_from_slice(&serial.to_be_bytes());
    let serial = SerialNumber::new(&serial_bytes).map_err(|e| err(&e))?;
    let builder = CertificateBuilder::new(profile, serial, validity, spki).map_err(|e| err(&e))?;
    let signer = SigningKey::<Sha256>::new(issuer_key.0.clone());
    let cert: X509 = builder
        .build::<_, rsa::pkcs1v15::Signature>(&signer)
        .map_err(|e| err(&e))?;
    let der = cert.to_der().map_err(|e| err(&e))?;
    Ok(Certificate { der, cert })
}

fn validity(from: Timestamp, years: u32) -> Result<Validity> {
    let start = std::time::UNIX_EPOCH + Duration::from_secs(from.unix().max(0) as u64);
    let end = start + Duration::from_secs(u64::from(years) * 365 * 86_400);
    let t = |s| {
        x509_cert::time::Time::try_from(s)
            .map_err(|e: der::Error| Error::Certificate(e.to_string()))
    };
    Ok(Validity::new(t(start)?, t(end)?))
}

/// `dnQualifier` = base64(SHA-1(DER of the RSAPublicKey)), per ST 430-2.
pub fn dn_qualifier(key: &RsaPublicKey) -> Result<String> {
    let spki = key
        .to_public_key_der()
        .map_err(|e| Error::Crypto(e.to_string()))?;
    let spki = SubjectPublicKeyInfoRef::from_der(spki.as_bytes())
        .map_err(|e| Error::Crypto(e.to_string()))?;
    let bits = spki
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| Error::Crypto("unaligned key".into()))?;
    Ok(B64.encode(Sha1::digest(bits)))
}

/// `O, OU, CN, dnQualifier`, each in its own RDN.
fn dcp_name(o: &str, ou: &str, cn: &str, key: &RsaPublicKey) -> Result<Name> {
    let dnq = dn_qualifier(key)?;
    let rdn = |oid: &str, value: der::Any| -> Result<RelativeDistinguishedName> {
        let atv = AttributeTypeAndValue {
            oid: der::oid::ObjectIdentifier::from_str(oid).expect("valid OID"),
            value,
        };
        Ok(RelativeDistinguishedName::from(
            SetOfVec::try_from(vec![atv]).map_err(|e| Error::Certificate(e.to_string()))?,
        ))
    };
    // DCI requires PrintableString for every name attribute (ClairMeta checks this).
    let printable_of = |s: &str| -> Result<der::Any> {
        Ok(der::Any::from(PrintableStringRef::new(s).map_err(|e| {
            Error::Certificate(format!("{s:?} is not printable: {e}"))
        })?))
    };
    let printable = der::Any::from(
        PrintableStringRef::new(&dnq)
            .map_err(|e| Error::Certificate(format!("dnQualifier: {e}")))?,
    );
    let rdns = vec![
        rdn(OID_O, printable_of(o)?)?,
        rdn(OID_OU, printable_of(ou)?)?,
        rdn(OID_CN, printable_of(cn)?)?,
        rdn(OID_DN_QUALIFIER, printable)?,
    ];
    // A Name is a SEQUENCE OF RDNs; build it through DER, the crate's checked path.
    let der = rdns
        .to_der()
        .map_err(|e| Error::Certificate(e.to_string()))?;
    Name::from_der(&der).map_err(|e| Error::Certificate(e.to_string()))
}

fn attribute(name: &Name, oid: &str) -> Option<String> {
    let oid = der::oid::ObjectIdentifier::from_str(oid).ok()?;
    name.iter_rdn()
        .flat_map(|rdn| rdn.iter())
        .find(|a| a.oid == oid)
        .and_then(|a| any_to_string(&a.value))
}

fn any_to_string(v: &der::Any) -> Option<String> {
    std::str::from_utf8(v.value()).ok().map(str::to_string)
}

/// RFC 2253 string: RDNs in reverse order, short names, `\`-escaped specials.
fn rfc2253(name: &Name) -> String {
    let short = |oid: &der::oid::ObjectIdentifier| match oid.to_string().as_str() {
        OID_O => "O".to_string(),
        OID_OU => "OU".to_string(),
        OID_CN => "CN".to_string(),
        OID_DN_QUALIFIER => "dnQualifier".to_string(),
        "2.5.4.6" => "C".to_string(),
        "2.5.4.8" => "ST".to_string(),
        "2.5.4.7" => "L".to_string(),
        other => other.to_string(),
    };
    let escape = |s: &str| {
        let mut out = String::new();
        for (i, ch) in s.chars().enumerate() {
            let special = matches!(ch, ',' | '+' | '"' | '\\' | '<' | '>' | ';')
                || (i == 0 && (ch == '#' || ch == ' '))
                || (i == s.chars().count() - 1 && ch == ' ');
            if special {
                out.push('\\');
            }
            out.push(ch);
        }
        out
    };
    let rdns: Vec<String> = name
        .iter_rdn()
        .map(|rdn| {
            rdn.iter()
                .map(|a| {
                    format!(
                        "{}={}",
                        short(&a.oid),
                        escape(&any_to_string(&a.value).unwrap_or_default())
                    )
                })
                .collect::<Vec<_>>()
                .join("+")
        })
        .collect();
    rdns.into_iter().rev().collect::<Vec<_>>().join(",")
}

/// Big-endian unsigned bytes → decimal string.
fn decimal(bytes: &[u8]) -> String {
    // Little-endian base-10 digits, multiplied by 256 and added to for each input byte.
    let mut digits = vec![0u8];
    for &b in bytes {
        let mut carry = b as u32;
        for d in digits.iter_mut() {
            let v = *d as u32 * 256 + carry;
            *d = (v % 10) as u8;
            carry = v / 10;
        }
        while carry > 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    digits.iter().rev().map(|d| char::from(b'0' + d)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_conversion() {
        assert_eq!(decimal(&[0]), "0");
        assert_eq!(decimal(&[1, 0]), "256");
        assert_eq!(
            decimal(&[0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            "9223372036854775807"
        );
    }

    #[test]
    fn rfc2253_escapes() {
        let key = PrivateKey::generate().unwrap();
        let name = dcp_name("Ketcom, Inc", "U", "CS.x", &key.public_key()).unwrap();
        let s = rfc2253(&name);
        assert!(s.starts_with("dnQualifier="), "{s}");
        assert!(s.ends_with(",CN=CS.x,OU=U,O=Ketcom\\, Inc"), "{s}");
    }
}
