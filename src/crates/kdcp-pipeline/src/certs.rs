//! The global config folder and KDCP's signer certificate chain (plan §5.5): generated on
//! first use, then reused so every DCP from this machine carries the same signer.

use std::path::{Path, PathBuf};

use anyhow::Context;
use kdcp_core::Timestamp;
use kdcp_crypto::{CertificateChain, ChainSpec, PrivateKey, Signer, generate_chain};

/// `$KDCP_CONFIG_DIR`, else the platform config folder (`~/Library/Application Support/kdcp`
/// on macOS).
pub fn config_dir() -> PathBuf {
    std::env::var_os("KDCP_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::config_dir().map(|d| d.join("kdcp")))
        .unwrap_or_else(|| PathBuf::from(".kdcp"))
}

const CHAIN_FILE: &str = "signer-chain.pem";
const KEY_FILE: &str = "signer-key.pem";

/// Loads `<config>/certs/signer-*.pem`, generating and saving a new chain the first time.
pub fn load_or_create_signer(config: &Path) -> anyhow::Result<Signer> {
    let dir = config.join("certs");
    let (chain_path, key_path) = (dir.join(CHAIN_FILE), dir.join(KEY_FILE));
    if chain_path.exists() && key_path.exists() {
        let chain = CertificateChain::from_pem(&std::fs::read_to_string(&chain_path)?)
            .with_context(|| format!("{}", chain_path.display()))?;
        let key = PrivateKey::from_pem(&std::fs::read_to_string(&key_path)?)
            .with_context(|| format!("{}", key_path.display()))?;
        return Ok(Signer { chain, key });
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("{}", dir.display()))?;
    // Valid from yesterday so clock skew between machines can't make it "not yet valid".
    let signer = generate_chain(&ChainSpec::kdcp_signer(
        Timestamp::now().add_seconds(-86_400),
    ))?;
    std::fs::write(&chain_path, signer.chain.to_pem())?;
    write_private(&key_path, signer.key.to_pem().as_bytes())?;
    tracing::info!(
        "generated a new signer certificate chain in {}",
        dir.display()
    );
    Ok(signer)
}

#[cfg(unix)]
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(data)
}

#[cfg(not(unix))]
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_once_then_reuses() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_or_create_signer(dir.path()).unwrap();
        let b = load_or_create_signer(dir.path()).unwrap();
        assert_eq!(a.chain.leaf().thumbprint(), b.chain.leaf().thumbprint());
        a.chain.validate().unwrap();
    }
}
