use std::io;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// The data is damaged or breaks the format's rules.
    #[error("invalid data: {0}")]
    Invalid(String),
    /// A valid stream that uses a feature Ketkino doesn't handle.
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("end of stream")]
    Eof,
    #[error("cancelled")]
    Cancelled,
}

impl Error {
    pub fn invalid(msg: impl Into<String>) -> Self {
        Error::Invalid(msg.into())
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Error::Unsupported(msg.into())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

static PANICS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many panics [`guard`] has turned into errors in this process. Tests (and the fuzzer)
/// assert it stays at zero: a caught panic is a bug in a demuxer or decoder, survived.
pub fn caught_panics() -> u64 {
    PANICS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Runs `f`, turning a panic inside it into an error. Demuxers and decoders wrap vendored or
/// third-party code that parses untrusted files; a bug there must fail one file, not the app.
pub fn guard<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            PANICS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let msg = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            Err(Error::Invalid(format!("internal error in {what}: {msg}")))
        }
    }
}
