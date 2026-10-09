//! D-Cinema cryptography: certificate chains (ST 430-2), XML canonicalization and enveloped
//! XML signatures (as used in CPLs, PKLs and KDMs).

mod c14n;
mod cert;
mod dsig;

pub use c14n::{canonicalize, canonicalize_without_comments};
pub use cert::{
    Certificate, CertificateChain, ChainSpec, PrivateKey, Signer, dn_qualifier, encrypt_oaep,
    generate_chain,
};
pub use dsig::{Algorithm, DSIG_NS, sign_enveloped, sign_ids, verify_enveloped};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("certificate: {0}")]
    Certificate(String),
    #[error("crypto: {0}")]
    Crypto(String),
    #[error("XML: {0}")]
    Xml(String),
    #[error("signature does not verify: {0}")]
    BadSignature(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
