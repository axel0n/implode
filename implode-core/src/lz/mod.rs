//! LZ stage: match finding and long distance matching.

pub mod ldm;
pub mod matcher;

pub use ldm::{Ldm, LdmConfig};
pub use matcher::{
    Config as MatchConfig, Match, MatchFinder, MatchFinderBase, MultiHashMatchFinder, Parse,
};

/// One parsed token: either a literal byte or a match.
///
/// `offset == 0` means literal (`len` unused). Otherwise `len >= 3` and `offset` is a
/// 1-based distance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    /// 1-based match distance, `0` for a literal.
    pub offset: u32,
    /// Match length; for a literal the literal byte is stored here.
    pub len: u32,
}

impl Token {
    /// A literal token.
    #[inline]
    pub const fn lit(byte: u8) -> Token {
        Token {
            offset: 0,
            len: byte as u32,
        }
    }

    /// A match token.
    #[inline]
    pub const fn m(offset: u32, len: u32) -> Token {
        Token { offset, len }
    }

    /// Is this a literal?
    #[inline]
    pub const fn is_literal(&self) -> bool {
        self.offset == 0
    }

    /// Literal byte, if this is a literal.
    #[inline]
    pub const fn literal_byte(&self) -> Option<u8> {
        if self.offset == 0 {
            Some(self.len as u8)
        } else {
            None
        }
    }
}
