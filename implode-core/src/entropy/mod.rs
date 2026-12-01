//! Entropy coding backends.
//!
//! v0.1 ships exactly one backend: [`rans`], a table-based rANS coder. The module is
//! kept behind this façade so a second backend (arithmetic coding, an
//! "experimental max" coder) can be added without touching the pipelines.

pub mod fse;
pub mod huffman;
pub mod rans;
pub mod rans64;
pub mod rc;

pub use huffman::{build_huffman_codes, HuffmanCode, HuffmanCodec, HuffmanDual, MAX_CODE_LEN};
pub use rans::{
    BitReader, BitWriter, Model, RansDecoder, RansEncoder, MAX_MATCH_LEN, MAX_OFFSET, PROB_TOTAL,
    RENORM_SHIFT, SCALE_BITS, SLOT_MASK, STATE_BYTES, STATE_LO, UNIFORM_PRIOR,
};

/// Identifier of the entropy backend a chunk was coded with.
///
/// Written into the chunk header so a future decoder can dispatch, and so a chunk coded
/// by a newer backend fails cleanly instead of producing garbage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Backend {
    /// Body is the chunk's input verbatim. Used by the raw-store fallback (compression did
    /// not pay) and by the already-compressed passthrough.
    #[default]
    Store = 0,
    /// rANS, normalised 12-bit tables. The v0.1 compression backend.
    Rans = 1,
    /// Reserved for an arithmetic coder ("Neutron Extrah"). Never written by v0.1, and
    /// reserved on the wire so a future backend does not need a new chunk format.
    Arith = 2,
    /// Huffman literals with rANS for other streams. Chunk v7+.
    Huff = 3,
    /// tANS/FSE literals with the rANS model tables (v20 experiment).
    Fse = 5,
    /// Block-adaptive tANS/FSE literals; each block carries its own per-context tables
    /// (v21 experiment).
    FseBlocks = 6,
}

impl Backend {
    /// Decode from the chunk header byte.
    pub fn from_u8(v: u8) -> crate::Result<Backend> {
        match v {
            0 => Ok(Backend::Store),
            1 => Ok(Backend::Rans),
            3 => Ok(Backend::Huff),
            5 => Ok(Backend::Fse),
            6 => Ok(Backend::FseBlocks),
            other => Err(crate::Error::CorruptStream(match other {
                2 => "chunk uses an entropy backend this build does not implement".into(),
                _ => "unknown entropy backend tag".into(),
            })),
        }
    }

    /// Short name, for verbose output.
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Store => "store",
            Backend::Rans => "rans",
            Backend::Arith => "arith",
            Backend::Huff => "huff",
            Backend::Fse => "fse",
            Backend::FseBlocks => "fse-blocks",
        }
    }
}
