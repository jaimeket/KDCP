//! The cinemas and screens database (`cinemas.json` in the config folder): who receives KDMs,
//! with each screen's certificate and trusted devices.

use std::path::Path;
use std::time::SystemTime;

use kdcp_core::Uuid;
use kdcp_crypto::{Certificate, CertificateChain};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Screen {
    pub id: Uuid,
    pub name: String,
    pub notes: String,
    /// The screen's leaf certificate (PEM).
    pub certificate_pem: String,
    /// Thumbprints (base64) of other devices that may use the keys
    /// (Multiple Modified Transitional 1).
    pub trusted_devices: Vec<String>,
}

impl Default for Screen {
    fn default() -> Self {
        Screen {
            id: Uuid::new_v4(),
            name: String::new(),
            notes: String::new(),
            certificate_pem: String::new(),
            trusted_devices: Vec::new(),
        }
    }
}

impl Screen {
    pub fn certificate(&self) -> Option<Certificate> {
        Certificate::from_pem(&self.certificate_pem).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cinema {
    pub id: Uuid,
    pub name: String,
    pub emails: Vec<String>,
    pub notes: String,
    /// Local time zone, minutes east of UTC (for KDM validity windows).
    pub utc_offset_minutes: i32,
    pub screens: Vec<Screen>,
}

impl Default for Cinema {
    fn default() -> Self {
        Cinema {
            id: Uuid::new_v4(),
            name: String::new(),
            emails: Vec::new(),
            notes: String::new(),
            utc_offset_minutes: 0,
            screens: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CinemaDb {
    pub cinemas: Vec<Cinema>,
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("{0}: {1}")]
    Io(std::path::PathBuf, std::io::Error),
    #[error("{0}: {1}")]
    Parse(std::path::PathBuf, serde_json::Error),
}

pub const FILE: &str = "cinemas.json";

impl CinemaDb {
    /// Loads `<config>/cinemas.json`; a missing file is an empty database.
    pub fn load(config_dir: &Path) -> Result<CinemaDb, DbError> {
        let path = config_dir.join(FILE);
        match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| DbError::Parse(path, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CinemaDb::default()),
            Err(e) => Err(DbError::Io(path, e)),
        }
    }

    pub fn save(&self, config_dir: &Path) -> Result<(), DbError> {
        std::fs::create_dir_all(config_dir).map_err(|e| DbError::Io(config_dir.into(), e))?;
        let path = config_dir.join(FILE);
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).expect("CinemaDb serialises");
        std::fs::write(&tmp, json).map_err(|e| DbError::Io(tmp.clone(), e))?;
        std::fs::rename(&tmp, &path).map_err(|e| DbError::Io(path, e))
    }

    /// Merges another database (an import): cinemas and screens with ids already present are
    /// kept as they are; new ones are added.
    pub fn merge(&mut self, other: CinemaDb) {
        for c in other.cinemas {
            match self.cinemas.iter_mut().find(|x| x.id == c.id) {
                None => self.cinemas.push(c),
                Some(mine) => {
                    for s in c.screens {
                        if !mine.screens.iter().any(|x| x.id == s.id) {
                            mine.screens.push(s);
                        }
                    }
                }
            }
        }
    }

    pub fn screen_count(&self) -> usize {
        self.cinemas.iter().map(|c| c.screens.len()).sum()
    }

    /// Finds a screen and its cinema by screen id.
    pub fn find_screen(&self, id: Uuid) -> Option<(&Cinema, &Screen)> {
        self.cinemas
            .iter()
            .find_map(|c| c.screens.iter().find(|s| s.id == id).map(|s| (c, s)))
    }
}

/// What importing a certificate file learned.
#[derive(Debug)]
pub struct ImportedCertificate {
    pub leaf: Certificate,
    /// Problems that make the certificate unusable.
    pub errors: Vec<String>,
    /// Things worth a second look.
    pub warnings: Vec<String>,
}

/// Reads a PEM file holding one certificate or a chain, picks the leaf (the certificate that
/// issued no other in the file), and checks it as a KDM recipient.
pub fn import_certificate(pem: &str, now: SystemTime) -> Result<ImportedCertificate, String> {
    let blocks: Vec<&str> = pem
        .split("-----END CERTIFICATE-----")
        .filter(|b| b.contains("-----BEGIN CERTIFICATE-----"))
        .collect();
    if blocks.is_empty() {
        return Err(
            "no certificate found (expected PEM text starting with -----BEGIN CERTIFICATE-----)"
                .into(),
        );
    }
    let certs: Vec<Certificate> = blocks
        .iter()
        .map(|b| Certificate::from_pem(&format!("{b}-----END CERTIFICATE-----\n")))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("not a valid certificate: {e}"))?;
    let leaf = certs
        .iter()
        .find(|c| {
            !certs
                .iter()
                .any(|o| o != *c && c.is_signed_by(o) == false && o.is_signed_by(c))
        })
        .unwrap_or(&certs[0])
        .clone();
    let (mut errors, mut warnings) = (Vec::new(), Vec::new());
    if now < leaf.not_before() {
        errors.push("the certificate is not valid yet".into());
    }
    if now > leaf.not_after() {
        errors.push("the certificate has expired".into());
    }
    if leaf.dn_qualifier().is_none() {
        warnings.push("the certificate has no dnQualifier (not an ST 430-2 certificate?)".into());
    }
    match leaf.common_name() {
        // Security manager (cinema servers), CS (DCP-o-matic's own decryption certificate),
        // LD and SPB (other secure devices).
        Some(cn) if ["SM", "CS", "LD", "SPB"].iter().any(|r| cn.starts_with(r)) => {}
        Some(cn) => warnings.push(format!(
            "the common name {cn:?} doesn't name a device role (SM.…, CS.…)"
        )),
        None => warnings.push("the certificate has no common name".into()),
    }
    if certs.len() > 1 {
        // Order the file's certificates leaf first (files list them in either direction).
        let mut ordered = vec![leaf.clone()];
        while let Some(next) = certs
            .iter()
            .find(|c| !ordered.contains(c) && ordered.last().is_some_and(|l| l.is_signed_by(c)))
        {
            ordered.push(next.clone());
        }
        let chain = CertificateChain(ordered);
        if chain.validate().is_err() {
            warnings.push("the certificates in the file don't form a valid chain".into());
        }
    }
    Ok(ImportedCertificate {
        leaf,
        errors,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kdcp_core::Timestamp;
    use kdcp_crypto::{ChainSpec, generate_chain};

    #[test]
    fn database_round_trips_and_merges() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = CinemaDb::load(dir.path()).unwrap();
        assert!(db.cinemas.is_empty());
        let mut c = Cinema {
            name: "Rex".into(),
            utc_offset_minutes: 120,
            ..Cinema::default()
        };
        c.screens.push(Screen {
            name: "1".into(),
            ..Screen::default()
        });
        db.cinemas.push(c.clone());
        db.save(dir.path()).unwrap();
        let loaded = CinemaDb::load(dir.path()).unwrap();
        assert_eq!(loaded, db);
        let mut other = CinemaDb::default();
        let mut c2 = c.clone();
        c2.screens.push(Screen {
            name: "2".into(),
            ..Screen::default()
        });
        other.cinemas.push(c2);
        other.cinemas.push(Cinema {
            name: "Odeon".into(),
            ..Cinema::default()
        });
        db.merge(other);
        assert_eq!((db.cinemas.len(), db.screen_count()), (2, 2));
    }

    #[test]
    fn imports_a_leaf_from_a_chain_and_flags_problems() {
        let from = Timestamp::from_utc(2026, 1, 1, 0, 0, 0);
        let s = generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap();
        let now = std::time::SystemTime::now();
        let one = import_certificate(&s.chain.leaf().to_pem(), now).unwrap();
        assert_eq!(one.leaf, *s.chain.leaf());
        let chain = import_certificate(&s.chain.to_pem(), now).unwrap();
        assert_eq!(
            chain.leaf,
            *s.chain.leaf(),
            "the leaf is picked out of a chain"
        );
        assert!(chain.errors.is_empty(), "{:?}", chain.errors);
        let far = now + std::time::Duration::from_secs(40 * 365 * 86_400);
        assert!(
            import_certificate(&s.chain.leaf().to_pem(), far)
                .unwrap()
                .errors[0]
                .contains("expired")
        );
        assert!(import_certificate("hello", now).is_err());
    }
}
