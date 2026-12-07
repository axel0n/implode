#![allow(clippy::needless_range_loop, clippy::same_item_push)]

use std::fmt;

pub mod bench;
pub mod checksum;
pub mod dict;
#[doc(hidden)]
pub mod difftest;
pub mod entropy;
pub mod filters;
pub mod format;
pub mod lz;
pub mod parallel;
pub mod pipeline;
pub mod progress;
pub mod quote;
pub mod routing;
pub mod stream;

pub use format::{ChunkEntry, ContentType, Header, LossyParams, Mode, Precision};
pub use progress::ChunkProgress;
pub use stream::{
    compress_stream, compress_stream_seek, compress_stream_to_vec, decompress_stream, Control,
    DecompressReport, Progress, WriteSeek, DEFAULT_MAX_BUFFERED_BODY,
};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    BadMagic([u8; 4]),
    UnsupportedVersion(u16),
    Format(String),
    Truncated {
        have: u64,
        need: u64,
    },
    CorruptStream(String),
    Internal(String),
    TooLarge(String),
    UnknownDictionary(u32),
    Unsupported(&'static str),
    Cancelled,
    Io {
        path: String,
        source: std::io::Error,
    },
}

impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        use Error::*;
        match (self, other) {
            (BadMagic(a), BadMagic(b)) => a == b,
            (UnsupportedVersion(a), UnsupportedVersion(b)) => a == b,
            (Format(a), Format(b)) | (CorruptStream(a), CorruptStream(b)) => a == b,
            (Truncated { have: a, need: b }, Truncated { have: c, need: d }) => a == c && b == d,
            (Internal(a), Internal(b)) | (TooLarge(a), TooLarge(b)) => a == b,
            (UnknownDictionary(a), UnknownDictionary(b)) => a == b,
            (Unsupported(a), Unsupported(b)) => a == b,
            (Cancelled, Cancelled) => true,
            (Io { path: p, source: a }, Io { path: q, source: b }) => {
                p == q && a.kind() == b.kind() && a.to_string() == b.to_string()
            }
            _ => false,
        }
    }
}

impl Eq for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadMagic(m) => write!(
                f,
                "not a .vdx container: bad magic {m:?} (expected \"VDX1\")"
            ),
            Error::UnsupportedVersion(v) => write!(
                f,
                "unsupported .vdx format version {v} (this build reads v1)"
            ),
            Error::Format(m) => write!(f, "invalid .vdx container: {m}"),
            Error::Truncated { have, need } => write!(
                f,
                "file is truncated. You'll regret what you didn't finish. (have {have} bytes, need {need})"
            ),
            Error::CorruptStream(m) => write!(f, "corrupt compressed stream: {m}"),
            Error::Internal(m) => write!(f, "implode internal error: {m}"),
            Error::TooLarge(m) => write!(f, "input too large: {m}"),
            Error::UnknownDictionary(id) => write!(f, "unknown dictionary id {id:#010x}"),
            Error::Unsupported(m) => write!(f, "unsupported feature: {m}"),
            Error::Cancelled => write!(f, "operation cancelled"),
            Error::Io { path, source } => write!(f, "i/o error on {path}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io {
            path: "<io>".into(),
            source: e,
        }
    }
}

pub fn io_err(path: impl Into<String>, e: std::io::Error) -> Error {
    Error::Io {
        path: path.into(),
        source: e,
    }
}

pub fn format_err(m: impl Into<String>) -> Error {
    Error::Format(m.into())
}
