//! Error type used by the library.

use std::fmt;
use std::io;

pub type SecResult<T> = Result<T, SecError>;

#[derive(Debug)]
pub enum SecError {
    Io(io::Error),
    Zip(zip::result::ZipError),
    UnsupportedCodec(String),
    UnsupportedFormat(String),
    Integrity(String),
    Message(String),
}

impl SecError {
    pub fn message(msg: impl Into<String>) -> Self {
        Self::Message(msg.into())
    }
}

impl fmt::Display for SecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Zip(err) => write!(f, "{err}"),
            Self::UnsupportedCodec(msg)
            | Self::UnsupportedFormat(msg)
            | Self::Integrity(msg)
            | Self::Message(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for SecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Zip(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for SecError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<zip::result::ZipError> for SecError {
    fn from(value: zip::result::ZipError) -> Self {
        Self::Zip(value)
    }
}
