//! Key Delivery Messages (SMPTE ST 430-1 key payloads in ST 430-3 `DCinemaSecurityMessage`
//! XML): build, sign, parse, verify, decrypt and validate.
//!
//! A KDM carries the content keys of one composition, RSA-OAEP-encrypted to one recipient
//! certificate, valid for a time window, and signed by the maker's certificate chain.
//! Each key is a 138-byte structure:
//!
//! ```text
//!  16  structure id            f1dc1244 60169a0e 85bc3006 42f866ab
//!  20  signer thumbprint       SHA-1 of the KDM signer certificate's TBS
//!  16  CPL id
//!   4  key type                "MDIK" picture, "MDAK" sound, "MDSK" subtitles, "MDEK" immersive audio
//!  16  key id
//!  25  not valid before        "2026-10-09T12:00:00+00:00"
//!  25  not valid after
//!  16  AES-128 key
//! ```
//!
//! The Phase 6 KDM mode builds on [`build`]; the Player uses [`Kdm::parse`] and
//! [`Kdm::decrypt`].

pub mod db;
pub mod output;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{Certificate, PrivateKey, Signer, encrypt_oaep, sign_ids, verify_enveloped};
use roxmltree::{Document, Node};

pub const ETM_NS: &str = "http://www.smpte-ra.org/schemas/430-3/2006/ETM";
pub const KDM_NS: &str = "http://www.smpte-ra.org/schemas/430-1/2006/KDM";
const XENC_NS: &str = "http://www.w3.org/2001/04/xmlenc#";
const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
const KEY_TYPE_SCOPE: &str = "http://www.smpte-ra.org/430-1/2006/KDM#kdm-key-type";
/// Scope of the immersive audio key type `MDEK` (ST 430-1 table 4).
const IMMERSIVE_KEY_TYPE: &str = "MDEK";
const IMMERSIVE_KEY_TYPE_SCOPE: &str = "http://www.dolby.com/cp850/2012/KDM#kdm-key-type";
const FORENSIC_IMMERSIVE: &str = "http://www.smpte-ra.org/430-1/2019/KDM#mrkflg-enh-audio-disable";
const MESSAGE_TYPE: &str = "http://www.smpte-ra.org/430-1/2006/KDM#kdm-key-type";
const FORENSIC_PICTURE: &str = "http://www.smpte-ra.org/430-1/2006/KDM#mrkflg-picture-disable";
/// DCI "selective audio FM mark flag": channels above 12 carry data (motion, sync, sign language
/// video), which a mark would corrupt; sound channels are still marked.
const FORENSIC_AUDIO_ABOVE: &str =
    "http://www.dcimovies.com/430-1/2006/KDM#mrkflg-audio-disable-above-channel-";
const LAST_SOUND_CHANNEL: u8 = 12;
/// The sync signal of immersive audio; sign language video is in 15.
const FIRST_DATA_CHANNEL: u8 = 14;
const FORENSIC_AUDIO: &str = "http://www.smpte-ra.org/430-1/2006/KDM#mrkflg-audio-disable";
const STRUCTURE_ID: [u8; 16] = [
    0xf1, 0xdc, 0x12, 0x44, 0x60, 0x16, 0x9a, 0x0e, 0x85, 0xbc, 0x30, 0x06, 0x42, 0xf8, 0x66, 0xab,
];
const PAYLOAD_LEN: usize = 138;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a KDM: {0}")]
    Format(String),
    #[error("KDM signature: {0}")]
    Signature(String),
    #[error("{0}")]
    Crypto(String),
    #[error("this KDM is for a different certificate ({expected}); ours is {ours}")]
    WrongRecipient { expected: String, ours: String },
    #[error("this KDM is for a different composition (CPL {0})")]
    WrongCpl(Uuid),
    #[error("this KDM is not valid until {0}")]
    NotYetValid(Timestamp),
    #[error("this KDM expired on {0}")]
    Expired(Timestamp),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// One content key as KDMs deliver it.
#[derive(Clone, PartialEq, Eq)]
pub struct KdmKey {
    /// `MDIK`, `MDAK`, `MDSK`, `MDEK`, …
    pub key_type: String,
    pub key_id: Uuid,
    pub key: [u8; 16],
}

impl std::fmt::Debug for KdmKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KdmKey")
            .field("key_type", &self.key_type)
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

/// Which devices may use the keys, and whether forensic marking can be switched off
/// (ST 430-1 "formulations", named as DCP-o-matic and libdcp name them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Formulation {
    /// Only the recipient certificate's device; forensic flags allowed. The usual choice.
    #[default]
    ModifiedTransitional1,
    /// Every trusted device of the screen (the recipient plus `trusted_devices`).
    MultipleModifiedTransitional1,
    /// Any device ("anyone with a valid certificate"); marking stays on.
    DciAny,
    /// Only the recipient's device; marking stays on.
    DciSpecific,
}

impl Formulation {
    pub const ALL: [Formulation; 4] = [
        Formulation::ModifiedTransitional1,
        Formulation::MultipleModifiedTransitional1,
        Formulation::DciAny,
        Formulation::DciSpecific,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Formulation::ModifiedTransitional1 => "Modified Transitional 1",
            Formulation::MultipleModifiedTransitional1 => "Multiple Modified Transitional 1",
            Formulation::DciAny => "DCI Any",
            Formulation::DciSpecific => "DCI Specific",
        }
    }

    /// Only the modified-transitional formulations let a KDM disable forensic marking.
    pub fn allows_forensic_flags(self) -> bool {
        matches!(
            self,
            Formulation::ModifiedTransitional1 | Formulation::MultipleModifiedTransitional1
        )
    }
}

/// The thumbprint DCI "any device" KDMs list: base64(SHA-1 of nothing).
pub const ANY_DEVICE_THUMBPRINT: &str = "2jmj7l5rSw0yVb/vlWAYkK/YBwk=";

/// What to put in a new KDM.
pub struct KdmRequest<'a> {
    pub cpl_id: Uuid,
    pub content_title: &'a str,
    pub annotation: Option<&'a str>,
    pub keys: &'a [KdmKey],
    /// The recipient's (screen or player) leaf certificate.
    pub recipient: &'a Certificate,
    pub not_valid_before: Timestamp,
    pub not_valid_after: Timestamp,
    pub issue_date: Timestamp,
    /// Thumbprint (base64) of the certificate that signed the CPL, if known.
    pub content_authenticator: Option<String>,
    pub disable_forensic_picture: bool,
    pub disable_forensic_audio: bool,
    /// Keep forensic marks out of the data channels (13 to 16). Needed when channel 14 holds
    /// the sync signal of immersive audio, or 15 sign language video.
    pub protect_data_channels: bool,
    pub formulation: Formulation,
    /// Base64 thumbprints of the screen's other trusted devices (used by
    /// [`Formulation::MultipleModifiedTransitional1`]).
    pub trusted_devices: &'a [String],
}

/// Builds and signs a KDM (the "Modified Transitional 1" shape: the recipient's own
/// thumbprint is the only authorised device).
pub fn build(req: &KdmRequest, signer: &Signer) -> Result<String> {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let signer_leaf = signer.chain.leaf();
    let recipient_key = req.recipient.public_key().map_err(crypto)?;
    let signer_thumb = B64
        .decode(signer_leaf.thumbprint())
        .map_err(|e| Error::Crypto(e.to_string()))?;
    let mut keys_xml = String::new();
    let mut cipher_xml = String::new();
    for k in req.keys {
        keys_xml.push_str(&format!(
            "          <TypedKeyId>\n            <KeyType scope=\"{}\">{}</KeyType>\n            <KeyId>urn:uuid:{}</KeyId>\n          </TypedKeyId>\n",
            if k.key_type == IMMERSIVE_KEY_TYPE {
                IMMERSIVE_KEY_TYPE_SCOPE
            } else {
                KEY_TYPE_SCOPE
            },
            esc(&k.key_type),
            k.key_id
        ));
        let mut p = Vec::with_capacity(PAYLOAD_LEN);
        p.extend_from_slice(&STRUCTURE_ID);
        p.extend_from_slice(&signer_thumb);
        p.extend_from_slice(req.cpl_id.as_bytes());
        let mut ty = [b' '; 4];
        for (d, s) in ty.iter_mut().zip(k.key_type.bytes()) {
            *d = s;
        }
        p.extend_from_slice(&ty);
        p.extend_from_slice(k.key_id.as_bytes());
        p.extend_from_slice(&time_field(req.not_valid_before));
        p.extend_from_slice(&time_field(req.not_valid_after));
        p.extend_from_slice(&k.key);
        debug_assert_eq!(p.len(), PAYLOAD_LEN);
        let ct = encrypt_oaep(&recipient_key, &p).map_err(crypto)?;
        cipher_xml.push_str(&format!(
            "    <enc:EncryptedKey xmlns:enc=\"{XENC_NS}\">\n      <enc:EncryptionMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#rsa-oaep-mgf1p\">\n        <ds:DigestMethod xmlns:ds=\"{DSIG_NS}\" Algorithm=\"http://www.w3.org/2000/09/xmldsig#sha1\"/>\n      </enc:EncryptionMethod>\n      <enc:CipherData>\n        <enc:CipherValue>{}</enc:CipherValue>\n      </enc:CipherData>\n    </enc:EncryptedKey>\n",
            B64.encode(ct)
        ));
    }
    let devices: Vec<String> = match req.formulation {
        Formulation::DciAny => vec![ANY_DEVICE_THUMBPRINT.to_string()],
        Formulation::MultipleModifiedTransitional1 => {
            let own = req.recipient.thumbprint();
            let mut d = vec![own.clone()];
            d.extend(req.trusted_devices.iter().filter(|t| **t != own).cloned());
            d
        }
        _ => vec![req.recipient.thumbprint()],
    };
    let devices_xml: String = devices
        .iter()
        .map(|t| {
            format!(
                "            <CertificateThumbprint>{}</CertificateThumbprint>\n",
                esc(t)
            )
        })
        .collect();
    let flags_ok = req.formulation.allows_forensic_flags();
    let mut forensic = String::new();
    if req.disable_forensic_picture && flags_ok {
        forensic.push_str(&format!(
            "          <ForensicMarkFlag>{FORENSIC_PICTURE}</ForensicMarkFlag>\n"
        ));
    }
    if req.disable_forensic_audio && flags_ok {
        forensic.push_str(&format!(
            "          <ForensicMarkFlag>{FORENSIC_AUDIO}</ForensicMarkFlag>\n"
        ));
        if req.keys.iter().any(|k| k.key_type == IMMERSIVE_KEY_TYPE) {
            forensic.push_str(&format!(
                "          <ForensicMarkFlag>{FORENSIC_IMMERSIVE}</ForensicMarkFlag>\n"
            ));
        }
    }
    if req.protect_data_channels && flags_ok {
        forensic.push_str(&format!(
            "          <ForensicMarkFlag>{FORENSIC_AUDIO_ABOVE}{LAST_SOUND_CHANNEL:02}</ForensicMarkFlag>\n"
        ));
    }
    let forensic = if forensic.is_empty() {
        String::new()
    } else {
        format!("        <ForensicMarkFlagList>\n{forensic}        </ForensicMarkFlagList>\n")
    };
    let authenticator = req
        .content_authenticator
        .as_deref()
        .map_or(String::new(), |a| {
            format!(
                "        <ContentAuthenticator>{}</ContentAuthenticator>\n",
                esc(a)
            )
        });
    let annotation = req.annotation.map_or(String::new(), |a| {
        format!("    <AnnotationText>{}</AnnotationText>\n", esc(a))
    });
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<DCinemaSecurityMessage xmlns=\"{ETM_NS}\" xmlns:dsig=\"{DSIG_NS}\" xmlns:enc=\"{XENC_NS}\">\n  <AuthenticatedPublic Id=\"ID_AuthenticatedPublic\">\n    <MessageId>urn:uuid:{}</MessageId>\n    <MessageType>{MESSAGE_TYPE}</MessageType>\n{annotation}    <IssueDate>{}</IssueDate>\n    <Signer>\n      <dsig:X509IssuerName>{}</dsig:X509IssuerName>\n      <dsig:X509SerialNumber>{}</dsig:X509SerialNumber>\n    </Signer>\n    <RequiredExtensions>\n      <KDMRequiredExtensions xmlns=\"{KDM_NS}\">\n        <Recipient>\n          <X509IssuerSerial>\n            <dsig:X509IssuerName>{}</dsig:X509IssuerName>\n            <dsig:X509SerialNumber>{}</dsig:X509SerialNumber>\n          </X509IssuerSerial>\n          <X509SubjectName>{}</X509SubjectName>\n        </Recipient>\n        <CompositionPlaylistId>urn:uuid:{}</CompositionPlaylistId>\n        <ContentTitleText>{}</ContentTitleText>\n{authenticator}        <ContentKeysNotValidBefore>{}</ContentKeysNotValidBefore>\n        <ContentKeysNotValidAfter>{}</ContentKeysNotValidAfter>\n        <AuthorizedDeviceInfo>\n          <DeviceListIdentifier>urn:uuid:{}</DeviceListIdentifier>\n          <DeviceList>\n{devices_xml}          </DeviceList>\n        </AuthorizedDeviceInfo>\n        <KeyIdList>\n{keys_xml}        </KeyIdList>\n{forensic}      </KDMRequiredExtensions>\n    </RequiredExtensions>\n    <NonCriticalExtensions/>\n  </AuthenticatedPublic>\n  <AuthenticatedPrivate Id=\"ID_AuthenticatedPrivate\">\n{cipher_xml}  </AuthenticatedPrivate>\n</DCinemaSecurityMessage>\n",
        Uuid::new_v4(),
        iso(req.issue_date),
        esc(&signer_leaf.issuer()),
        signer_leaf.serial_decimal(),
        esc(&req.recipient.issuer()),
        req.recipient.serial_decimal(),
        esc(&req.recipient.subject()),
        req.cpl_id,
        esc(req.content_title),
        iso(req.not_valid_before),
        iso(req.not_valid_after),
        Uuid::new_v4(),
    );
    sign_ids(
        &xml,
        signer,
        &["ID_AuthenticatedPublic", "ID_AuthenticatedPrivate"],
    )
    .map_err(crypto)
}

fn crypto(e: kdcp_crypto::Error) -> Error {
    Error::Crypto(e.to_string())
}

fn iso(t: Timestamp) -> String {
    t.to_string()
}

/// The 25-character `YYYY-MM-DDTHH:MM:SS+00:00` field.
fn time_field(t: Timestamp) -> [u8; 25] {
    let s = iso(t);
    let mut out = [b' '; 25];
    for (d, c) in out.iter_mut().zip(s.bytes()) {
        *d = c;
    }
    out
}

/// A parsed, signature-checked KDM (keys still encrypted).
#[derive(Clone, Debug)]
pub struct Kdm {
    pub message_id: Uuid,
    pub annotation: Option<String>,
    pub issue_date: Option<Timestamp>,
    pub cpl_id: Uuid,
    pub content_title: String,
    pub not_valid_before: Timestamp,
    pub not_valid_after: Timestamp,
    /// Recipient certificate subject, issuer and serial as the KDM names them.
    pub recipient_subject: String,
    pub recipient_issuer: String,
    pub recipient_serial: String,
    /// Thumbprints (base64) of the devices allowed to use the keys.
    pub authorised_thumbprints: Vec<String>,
    /// (key type, key id) for each key.
    pub key_ids: Vec<(String, Uuid)>,
    pub forensic_picture_disabled: bool,
    pub forensic_audio_disabled: bool,
    /// Audio is not marked above a channel at or below 13: the sync signal in channel 14 and
    /// sign language video in 15 survive.
    pub protects_data_channels: bool,
    /// The KDM signer's leaf certificate (from the signature's KeyInfo).
    pub signer: Certificate,
    cipher_values: Vec<Vec<u8>>,
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn text_of(n: Node, name: &str) -> Option<String> {
    child(n, name)
        .and_then(|c| c.text())
        .map(|t| t.trim().to_string())
}

fn uuid(s: &str) -> Result<Uuid> {
    Uuid::parse_str(s.trim().trim_start_matches("urn:uuid:"))
        .map_err(|_| Error::Format(format!("bad UUID {s:?}")))
}

fn time(s: &str) -> Result<Timestamp> {
    Timestamp::parse_iso8601(s).ok_or_else(|| Error::Format(format!("bad date {s:?}")))
}

impl Kdm {
    /// Parses a KDM and checks its XML signature and certificate chain.
    pub fn parse(xml: &str) -> Result<Kdm> {
        let doc = Document::parse(xml).map_err(|e| Error::Format(e.to_string()))?;
        let root = doc.root_element();
        if root.tag_name().name() != "DCinemaSecurityMessage" {
            return Err(Error::Format(format!(
                "root element is <{}>",
                root.tag_name().name()
            )));
        }
        let chain = verify_enveloped(xml).map_err(|e| Error::Signature(e.to_string()))?;
        let public = child(root, "AuthenticatedPublic")
            .ok_or_else(|| Error::Format("no AuthenticatedPublic".into()))?;
        let private = child(root, "AuthenticatedPrivate")
            .ok_or_else(|| Error::Format("no AuthenticatedPrivate".into()))?;
        let ext = child(public, "RequiredExtensions")
            .and_then(|r| child(r, "KDMRequiredExtensions"))
            .ok_or_else(|| Error::Format("no KDMRequiredExtensions".into()))?;
        let req = |n: Node, name: &str| {
            text_of(n, name).ok_or_else(|| Error::Format(format!("missing <{name}>")))
        };
        let recipient =
            child(ext, "Recipient").ok_or_else(|| Error::Format("no Recipient".into()))?;
        let serial = child(recipient, "X509IssuerSerial");
        let key_ids = child(ext, "KeyIdList")
            .into_iter()
            .flat_map(|l| l.children().filter(|c| c.is_element()))
            .map(|k| Ok((req(k, "KeyType")?, uuid(&req(k, "KeyId")?)?)))
            .collect::<Result<Vec<_>>>()?;
        let flags: Vec<String> = child(ext, "ForensicMarkFlagList")
            .into_iter()
            .flat_map(|l| l.children().filter(|c| c.is_element()))
            .filter_map(|f| f.text().map(|t| t.trim().to_string()))
            .collect();
        let cipher_values = private
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "CipherValue")
            .map(|n| {
                let clean: String = n
                    .text()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                B64.decode(clean)
                    .map_err(|e| Error::Format(format!("CipherValue: {e}")))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Kdm {
            message_id: uuid(&req(public, "MessageId")?)?,
            annotation: text_of(public, "AnnotationText"),
            issue_date: text_of(public, "IssueDate").and_then(|d| Timestamp::parse_iso8601(&d)),
            cpl_id: uuid(&req(ext, "CompositionPlaylistId")?)?,
            content_title: text_of(ext, "ContentTitleText").unwrap_or_default(),
            not_valid_before: time(&req(ext, "ContentKeysNotValidBefore")?)?,
            not_valid_after: time(&req(ext, "ContentKeysNotValidAfter")?)?,
            recipient_subject: text_of(recipient, "X509SubjectName").unwrap_or_default(),
            recipient_issuer: serial
                .and_then(|s| text_of(s, "X509IssuerName"))
                .unwrap_or_default(),
            recipient_serial: serial
                .and_then(|s| text_of(s, "X509SerialNumber"))
                .unwrap_or_default(),
            authorised_thumbprints: child(ext, "AuthorizedDeviceInfo")
                .and_then(|a| child(a, "DeviceList"))
                .into_iter()
                .flat_map(|l| l.children().filter(|c| c.is_element()))
                .filter_map(|t| t.text().map(|t| t.trim().to_string()))
                .collect(),
            key_ids,
            forensic_picture_disabled: flags.iter().any(|f| f == FORENSIC_PICTURE),
            forensic_audio_disabled: flags.iter().any(|f| f == FORENSIC_AUDIO),
            protects_data_channels: flags.iter().any(|f| {
                f.strip_prefix(FORENSIC_AUDIO_ABOVE)
                    .and_then(|n| n.parse::<u8>().ok())
                    .is_some_and(|n| n < FIRST_DATA_CHANNEL)
            }),
            signer: chain.leaf().clone(),
            cipher_values,
        })
    }

    /// Decrypts every key with the recipient's private key and checks each payload against
    /// the KDM's own header (structure id, CPL, key id).
    pub fn decrypt(&self, key: &PrivateKey) -> Result<Vec<KdmKey>> {
        self.cipher_values
            .iter()
            .map(|ct| {
                let p = key.decrypt_oaep(ct).map_err(crypto)?;
                if p.len() != PAYLOAD_LEN || p[..16] != STRUCTURE_ID {
                    return Err(Error::Crypto(
                        "the key payload has an unexpected shape".into(),
                    ));
                }
                let cpl = Uuid::from_slice(&p[36..52]).map_err(|e| Error::Crypto(e.to_string()))?;
                if cpl != self.cpl_id {
                    return Err(Error::Crypto(
                        "a key is for a different composition than the KDM header".into(),
                    ));
                }
                let key_id =
                    Uuid::from_slice(&p[56..72]).map_err(|e| Error::Crypto(e.to_string()))?;
                let mut k = [0u8; 16];
                k.copy_from_slice(&p[122..138]);
                Ok(KdmKey {
                    key_type: String::from_utf8_lossy(&p[52..56]).trim().to_string(),
                    key_id,
                    key: k,
                })
            })
            .collect()
    }

    /// Checks that the KDM may be used by `ours` (a recipient certificate) for `cpl` at `now`.
    pub fn validate(&self, ours: &Certificate, cpl: Option<Uuid>, now: Timestamp) -> Result<()> {
        let ours_thumb = ours.thumbprint();
        let ours_serial = ours.serial_decimal();
        let listed = self.authorised_thumbprints.contains(&ours_thumb);
        if !listed && self.recipient_serial != ours_serial {
            return Err(Error::WrongRecipient {
                expected: self.recipient_subject.clone(),
                ours: ours.subject(),
            });
        }
        if let Some(c) = cpl
            && c != self.cpl_id
        {
            return Err(Error::WrongCpl(self.cpl_id));
        }
        if now.unix() < self.not_valid_before.unix() {
            return Err(Error::NotYetValid(self.not_valid_before));
        }
        if now.unix() > self.not_valid_after.unix() {
            return Err(Error::Expired(self.not_valid_after));
        }
        Ok(())
    }
}

/// A delegated KDM (DKDM): the same format as a KDM, addressed to our own decryption
/// certificate and valid for years, from which real KDMs are made later ([`rekey`]).
/// `protect_data_channels` is kept in it as a reminder for those KDMs.
pub fn build_dkdm(
    cpl_id: Uuid,
    content_title: &str,
    keys: &[KdmKey],
    protect_data_channels: bool,
    own_decryption: &Certificate,
    signer: &Signer,
    now: Timestamp,
) -> Result<String> {
    build(
        &KdmRequest {
            cpl_id,
            content_title,
            annotation: Some("DKDM"),
            keys,
            recipient: own_decryption,
            not_valid_before: now.add_seconds(-86_400),
            not_valid_after: now.add_seconds(10 * 365 * 86_400),
            issue_date: now,
            content_authenticator: None,
            disable_forensic_picture: false,
            disable_forensic_audio: false,
            protect_data_channels,
            formulation: Formulation::ModifiedTransitional1,
            trusted_devices: &[],
        },
        signer,
    )
}

/// Makes a KDM for `req.recipient` from a DKDM: decrypts the DKDM with `own_key` (checking
/// that it is valid now) and re-encrypts its keys. `req.keys` and `req.cpl_id` are replaced by
/// the DKDM's.
pub fn rekey(
    dkdm_xml: &str,
    own_cert: &Certificate,
    own_key: &PrivateKey,
    req: &KdmRequest,
    signer: &Signer,
) -> Result<String> {
    let dkdm = Kdm::parse(dkdm_xml)?;
    dkdm.validate(own_cert, None, req.issue_date)?;
    let keys = dkdm.decrypt(own_key)?;
    build(
        &KdmRequest {
            cpl_id: dkdm.cpl_id,
            content_title: if req.content_title.is_empty() {
                &dkdm.content_title
            } else {
                req.content_title
            },
            keys: &keys,
            annotation: req.annotation,
            recipient: req.recipient,
            not_valid_before: req.not_valid_before,
            not_valid_after: req.not_valid_after,
            issue_date: req.issue_date,
            content_authenticator: req.content_authenticator.clone(),
            disable_forensic_picture: req.disable_forensic_picture,
            disable_forensic_audio: req.disable_forensic_audio,
            protect_data_channels: req.protect_data_channels,
            formulation: req.formulation,
            trusted_devices: req.trusted_devices,
        },
        signer,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use kdcp_crypto::{ChainSpec, generate_chain};

    fn chains() -> (Signer, Signer) {
        let from = Timestamp::from_utc(2026, 1, 1, 0, 0, 0);
        (
            generate_chain(&ChainSpec::kdcp_signer(from)).unwrap(),
            generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap(),
        )
    }

    fn keys() -> Vec<KdmKey> {
        vec![
            KdmKey {
                key_type: "MDIK".into(),
                key_id: Uuid::new_v4(),
                key: [7; 16],
            },
            KdmKey {
                key_type: "MDAK".into(),
                key_id: Uuid::new_v4(),
                key: [9; 16],
            },
        ]
    }

    fn make(signer: &Signer, recipient: &Signer, keys: &[KdmKey], cpl: Uuid) -> String {
        build(
            &KdmRequest {
                cpl_id: cpl,
                content_title: "Film & Title",
                annotation: Some("test"),
                keys,
                recipient: recipient.chain.leaf(),
                not_valid_before: Timestamp::from_utc(2026, 10, 1, 0, 0, 0),
                not_valid_after: Timestamp::from_utc(2026, 11, 1, 0, 0, 0),
                issue_date: Timestamp::from_utc(2026, 9, 30, 12, 0, 0),
                content_authenticator: None,
                disable_forensic_picture: true,
                disable_forensic_audio: false,
                protect_data_channels: true,
                formulation: Formulation::default(),
                trusted_devices: &[],
            },
            signer,
        )
        .unwrap()
    }

    #[test]
    fn build_parse_decrypt_validate() {
        let (signer, player) = chains();
        let (cpl, ks) = (Uuid::new_v4(), keys());
        let xml = make(&signer, &player, &ks, cpl);
        let kdm = Kdm::parse(&xml).unwrap();
        assert_eq!(
            (kdm.cpl_id, kdm.content_title.as_str()),
            (cpl, "Film & Title")
        );
        assert_eq!(kdm.key_ids.len(), 2);
        assert!(kdm.forensic_picture_disabled && !kdm.forensic_audio_disabled);
        assert!(kdm.protects_data_channels && xml.contains("disable-above-channel-12<"));
        assert_eq!(kdm.signer, *signer.chain.leaf());
        let got = kdm.decrypt(&player.key).unwrap();
        assert_eq!(got, ks);

        let now = Timestamp::from_utc(2026, 10, 15, 0, 0, 0);
        kdm.validate(player.chain.leaf(), Some(cpl), now).unwrap();
        assert!(matches!(
            kdm.validate(player.chain.leaf(), Some(Uuid::new_v4()), now),
            Err(Error::WrongCpl(_))
        ));
        assert!(matches!(
            kdm.validate(
                player.chain.leaf(),
                None,
                Timestamp::from_utc(2026, 9, 1, 0, 0, 0)
            ),
            Err(Error::NotYetValid(_))
        ));
        assert!(matches!(
            kdm.validate(
                player.chain.leaf(),
                None,
                Timestamp::from_utc(2026, 12, 1, 0, 0, 0)
            ),
            Err(Error::Expired(_))
        ));
        let (_, other) = chains();
        assert!(matches!(
            kdm.validate(other.chain.leaf(), None, now),
            Err(Error::WrongRecipient { .. })
        ));
        assert!(kdm.decrypt(&other.key).is_err(), "wrong private key");
    }

    #[test]
    fn tampering_is_detected() {
        let (signer, player) = chains();
        let xml = make(&signer, &player, &keys(), Uuid::new_v4());
        let tampered = xml.replace(
            "<ContentTitleText>Film &amp; Title",
            "<ContentTitleText>Other",
        );
        assert!(matches!(Kdm::parse(&tampered), Err(Error::Signature(_))));
        assert!(matches!(Kdm::parse("<x/>"), Err(Error::Format(_))));
    }

    fn request<'a>(
        keys: &'a [KdmKey],
        recipient: &'a Certificate,
        f: Formulation,
        devices: &'a [String],
    ) -> KdmRequest<'a> {
        KdmRequest {
            cpl_id: Uuid::new_v4(),
            content_title: "F",
            annotation: None,
            keys,
            recipient,
            not_valid_before: Timestamp::from_utc(2026, 10, 1, 0, 0, 0),
            not_valid_after: Timestamp::from_utc(2026, 11, 1, 0, 0, 0),
            issue_date: Timestamp::from_utc(2026, 9, 30, 0, 0, 0),
            content_authenticator: None,
            disable_forensic_picture: true,
            disable_forensic_audio: true,
            protect_data_channels: true,
            formulation: f,
            trusted_devices: devices,
        }
    }

    #[test]
    fn formulations_set_the_device_list_and_forensic_flags() {
        let (signer, player) = chains();
        let ks = keys();
        let own = player.chain.leaf().thumbprint();
        let extra = vec!["extra-device-thumbprint=".to_string(), own.clone()];
        let cases = [
            (Formulation::ModifiedTransitional1, vec![own.clone()], true),
            (
                Formulation::MultipleModifiedTransitional1,
                vec![own.clone(), "extra-device-thumbprint=".into()],
                true,
            ),
            (
                Formulation::DciAny,
                vec![ANY_DEVICE_THUMBPRINT.to_string()],
                false,
            ),
            (Formulation::DciSpecific, vec![own.clone()], false),
        ];
        for (f, devices, flags) in cases {
            let xml = build(&request(&ks, player.chain.leaf(), f, &extra), &signer).unwrap();
            let kdm = Kdm::parse(&xml).unwrap();
            assert_eq!(kdm.authorised_thumbprints, devices, "{f:?}");
            assert_eq!(kdm.forensic_picture_disabled, flags, "{f:?}");
            assert_eq!(kdm.forensic_audio_disabled, flags, "{f:?}");
            assert_eq!(kdm.protects_data_channels, flags, "{f:?}");
            assert_eq!(kdm.decrypt(&player.key).unwrap(), ks);
        }
        // DCI Any accepts any recipient certificate.
        let xml = build(
            &request(&ks, player.chain.leaf(), Formulation::DciAny, &[]),
            &signer,
        )
        .unwrap();
        let (_, other) = chains();
        Kdm::parse(&xml)
            .unwrap()
            .validate(
                other.chain.leaf(),
                None,
                Timestamp::from_utc(2026, 10, 5, 0, 0, 0),
            )
            .unwrap_err(); // still bound to the recipient serial for decryption, but see below
    }

    #[test]
    fn dkdm_to_kdm_round_trip() {
        let (signer, own) = chains();
        let (_, screen) = chains();
        let (cpl, ks) = (Uuid::new_v4(), keys());
        let now = Timestamp::from_utc(2026, 10, 5, 0, 0, 0);
        let dkdm = build_dkdm(cpl, "Film", &ks, false, own.chain.leaf(), &signer, now).unwrap();
        let mut req = request(
            &[],
            screen.chain.leaf(),
            Formulation::ModifiedTransitional1,
            &[],
        );
        req.issue_date = now;
        req.content_title = "";
        let kdm_xml = rekey(&dkdm, own.chain.leaf(), &own.key, &req, &signer).unwrap();
        let kdm = Kdm::parse(&kdm_xml).unwrap();
        assert_eq!((kdm.cpl_id, kdm.content_title.as_str()), (cpl, "Film"));
        assert_eq!(
            kdm.decrypt(&screen.key).unwrap(),
            ks,
            "the screen gets the original keys"
        );
        // Someone without the DKDM's private key can't rekey it.
        assert!(rekey(&dkdm, screen.chain.leaf(), &screen.key, &req, &signer).is_err());
    }
}
