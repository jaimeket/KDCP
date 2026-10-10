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
