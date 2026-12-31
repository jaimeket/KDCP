//! The encode cache: `<project>/cache/j2c/<2 hex>/<64 hex>.j2c`, keyed by a BLAKE3 hash of
//! everything that affects a frame's picture (source file identity and frame, image settings,
//! container, JPEG2000 parameters, encoder and its version). Safe to delete at any time.

use std::path::{Path, PathBuf};

pub type Key = [u8; 32];

/// Bump when encoder output changes in a way old cached frames must not be reused for.
/// v3: v2 has the hidden first frames of trimmed clips, under the wrong frame numbers.
pub const CACHE_VERSION: &str = "kdcp-j2c-v3";

pub struct FrameCache {
    dir: Option<PathBuf>,
}

impl FrameCache {
    /// A cache under `project_dir`, or a disabled one (`None`).
    pub fn new(project_dir: Option<&Path>) -> Self {
        FrameCache {
            dir: project_dir.map(|p| p.join("cache").join("j2c")),
        }
    }

    fn path(&self, key: &Key) -> Option<PathBuf> {
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        self.dir
            .as_ref()
            .map(|d| d.join(&hex[..2]).join(format!("{hex}.j2c")))
    }

    pub fn contains(&self, key: &Key) -> bool {
        self.path(key).is_some_and(|p| p.exists())
    }

    pub fn get(&self, key: &Key) -> Option<Vec<u8>> {
        std::fs::read(self.path(key)?).ok()
    }

    /// Stores a frame (temp file + rename, so a crash never leaves a truncated entry).
    pub fn put(&self, key: &Key, data: &[u8]) {
        let Some(path) = self.path(key) else { return };
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        let ok = path
            .parent()
            .is_some_and(|p| std::fs::create_dir_all(p).is_ok())
            && std::fs::write(&tmp, data).is_ok()
            && std::fs::rename(&tmp, &path).is_ok();
        if !ok {
            let _ = std::fs::remove_file(&tmp);
            tracing::warn!("could not write {}", path.display());
        }
    }
}

/// Identity of a source file for cache keys: path, size and modification time.
pub fn file_identity(path: &Path) -> String {
    let meta = std::fs::metadata(path).ok();
    let size = meta.as_ref().map_or(0, std::fs::Metadata::len);
    let mtime = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    format!("{}|{size}|{mtime}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_and_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let c = FrameCache::new(Some(dir.path()));
        let k = *blake3::hash(b"x").as_bytes();
        assert!(!c.contains(&k));
        c.put(&k, b"frame");
        assert_eq!(c.get(&k).as_deref(), Some(&b"frame"[..]));
        let off = FrameCache::new(None);
        off.put(&k, b"frame");
        assert!(off.get(&k).is_none());
    }
}
