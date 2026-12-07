pub mod fse;
pub mod huffman;
pub mod litmix;
pub mod rans;
pub mod rans64;
pub mod rc;

pub use huffman::{build_huffman_codes, HuffmanCode, HuffmanCodec, HuffmanDual, MAX_CODE_LEN};
pub use rans::{
    BitReader, BitWriter, Model, RansDecoder, RansEncoder, MAX_MATCH_LEN, MAX_OFFSET, PROB_TOTAL,
    RENORM_SHIFT, SCALE_BITS, SLOT_MASK, STATE_BYTES, STATE_LO, UNIFORM_PRIOR,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Backend {
    #[default]
    Store = 0,
    Rans = 1,
    Cm = 2,
    Huff = 3,
    Fast = 4,
    Fse = 5,
    FseBlocks = 6,
}

impl Backend {
    pub fn from_u8(v: u8) -> crate::Result<Backend> {
        match v {
            0 => Ok(Backend::Store),
            1 => Ok(Backend::Rans),
            2 => Ok(Backend::Cm),
            3 => Ok(Backend::Huff),
            4 => Ok(Backend::Fast),
            5 => Ok(Backend::Fse),
            6 => Ok(Backend::FseBlocks),
            _ => Err(crate::Error::CorruptStream(
                "unknown entropy backend tag".into(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Store => "store",
            Backend::Rans => "rans",
            Backend::Cm => "cm",
            Backend::Huff => "huff",
            Backend::Fast => "fast",
            Backend::Fse => "fse",
            Backend::FseBlocks => "fse-blocks",
        }
    }
}
