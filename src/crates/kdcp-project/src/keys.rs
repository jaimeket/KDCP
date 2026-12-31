//! `keys.kdcp`: the content keys of an encrypted film. JSON, written with mode 0600, never
//! logged. KDM mode reads it to make KDMs; re-making the DCP reuses the same keys so existing
//! KDMs keep working.

use std::path::Path;

use kdcp_core::Uuid;
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

pub const KEYS_FILE: &str = "keys.kdcp";

/// One AES-128 content key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEntry {
    /// The key id written in the MXF and CPL.
    pub id: Uuid,
    /// 16 bytes, lowercase hex.
    pub key: String,
    /// `MDIK` (picture), `MDAK` (sound), `MDSK` (subtitles) or `MDEK` (immersive audio), as
    /// KDMs label them.
    pub kind: String,
}

impl std::fmt::Debug for KeyEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyEntry")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyStore {
    pub keys: Vec<KeyEntry>,
}

impl KeyStore {
    /// Loads `keys.kdcp` from the project folder; a missing file is an empty store.
    pub fn load(project_dir: &Path) -> Result<KeyStore> {
        let file = project_dir.join(KEYS_FILE);
        match std::fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| Error::Parse(file, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(KeyStore::default()),
            Err(e) => Err(Error::Io(file, e)),
        }
    }

    /// Writes `keys.kdcp` readable by the owner only.
    pub fn save(&self, project_dir: &Path) -> Result<()> {
        let file = project_dir.join(KEYS_FILE);
        let json = serde_json::to_string_pretty(self).expect("KeyStore serialises");
        write_private(&file, json.as_bytes()).map_err(|e| Error::Io(file, e))
    }

    /// The first key of `kind`, if any.
    pub fn of_kind(&self, kind: &str) -> Option<&KeyEntry> {
        self.keys.iter().find(|k| k.kind == kind)
    }
}

#[cfg(unix)]
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(data)
}

#[cfg(not(unix))]
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_privately_and_hides_keys_in_debug() {
        let dir = tempfile::tempdir().unwrap();
        let store = KeyStore {
            keys: vec![KeyEntry {
                id: Uuid::new_v4(),
                key: "00112233445566778899aabbccddeeff".into(),
                kind: "MDIK".into(),
            }],
        };
        store.save(dir.path()).unwrap();
        assert_eq!(KeyStore::load(dir.path()).unwrap(), store);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(KEYS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!format!("{store:?}").contains("0011"));
        assert_eq!(
            KeyStore::load(&dir.path().join("none")).unwrap(),
            KeyStore::default()
        );
    }
}
