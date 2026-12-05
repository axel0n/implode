//! # Implode Engine
//!
//! `implode-core` is the compression library behind the **Implode Engine** and the
//! `.vdx` container used by Voidex.
//!
//! The library is organised as a pipeline:
//!
//! ```text
//!    raw bytes
//!       |
//!       v
//!  routing::sniff  ---> ContentPipeline (generic / image / audio / video / model / passthrough)
//!       |
//!       v
//!  filters (byte-delta, predictive)          <-- groundwork for media pipelines
//!       |
//!       v
//!  lz::matcher (hash chain, greedy|lazy|optimal)  +  lz::ldm (long distance matching)
//!       |  tokens: literals & (offset, length) sequences
//!       v
//!  entropy::rans  ---> literals / flags / offsets / lengths   (+ raw extra-bit stream)
//!       |
//!       v
//!  .vdx container: header (fixed + TLV + chunk table) + body
//! ```
//!
//! Design notes live in `DECISIONS.md`, the byte-level container spec in `FORMAT.md`
//! and the measured behaviour in `BENCHMARKS.md`.
// Codec loops index several parallel tables (symbol, frequency, code, state) by the
// same counter, and model tables are filled with repeated pushes of a prior value.
// Iterator rewrites of those hot loops obscure the table layout without helping.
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

/// Crate-wide result type.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by the engine.
///
/// Errors are coarse grained on purpose: the prototype optimises for "does it round
/// trip", not for precise diagnostics. Every error variant is checked by the
/// property tests in `tests/`.
///
/// `PartialEq` is implemented by hand rather than derived because [`Error::Io`] holds a
/// [`std::io::Error`], which is neither `Clone` nor `PartialEq`. Comparing the `kind` and
/// the rendered message is what the tests actually need, and it is what a human reads.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A byte string that was supposed to be a `.vdx` file was not.
    BadMagic([u8; 4]),
    /// The container declares a format version this build cannot read.
    UnsupportedVersion(u16),
    /// Structurally invalid container (bad lengths, bad fields, ...).
    Format(String),
    /// The file (or stream) ends before the bytes its header promises.
    Truncated {
        /// Bytes actually present in the region that ran short.
        have: u64,
        /// Bytes that region needs.
        need: u64,
    },
    /// A compressed stream (or chunk) could not be decoded.
    ///
    /// Owned rather than `&'static str` because the useful messages here are the ones
    /// that name a *value* ("chunk 3 claims 900 bytes, table says 40"), and those cannot
    /// be static.
    CorruptStream(String),
    /// Encoder state machine reached a state it should not be able to reach.
    Internal(String),
    /// Chunk table / chunk size limit exceeded.
    TooLarge(String),
    /// Dictionary id referenced by a container is not available locally.
    UnknownDictionary(u32),
    /// A feature that exists in the format but is not implemented in this build.
    Unsupported(&'static str),
    /// The caller cancelled the operation. No partial output should be kept.
    Cancelled,
    /// I/O failure, with the path preserved for a useful message.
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

/// Convenience: attach a path to an [`Error::Io`].
pub fn io_err(path: impl Into<String>, e: std::io::Error) -> Error {
    Error::Io {
        path: path.into(),
        source: e,
    }
}

/// Convenience: build an [`Error::Format`].
pub fn format_err(m: impl Into<String>) -> Error {
    Error::Format(m.into())
}
