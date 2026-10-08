//! File hashing for PKLs and CPLs: base64 of the SHA-1 of the whole file.

use std::io::Read;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use sha1::{Digest, Sha1};

/// Hashes a file in 1 MiB chunks. Calls `progress(bytes_done)` after each chunk.
pub fn hash_file(path: &Path, mut progress: impl FnMut(u64)) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(done);
    }
    Ok(B64.encode(hasher.finalize()))
}

pub fn hash_bytes(data: &[u8]) -> String {
    B64.encode(Sha1::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hash() {
        // SHA-1("abc") = a9993e36…; base64 of it:
        assert_eq!(hash_bytes(b"abc"), "qZk+NkcGgWq6PiVxeFDCbJzQ2J0=");
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(
            hash_file(&p, |_| {}).unwrap(),
            "qZk+NkcGgWq6PiVxeFDCbJzQ2J0="
        );
    }
}
