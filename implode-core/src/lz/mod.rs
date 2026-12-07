pub mod ldm;
pub mod matcher;

pub use ldm::{Ldm, LdmConfig};
pub use matcher::{
    Config as MatchConfig, Match, MatchFinder, MatchFinderBase, MultiHashMatchFinder, Parse,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub offset: u32,
    pub len: u32,
}

impl Token {
    #[inline]
    pub const fn lit(byte: u8) -> Token {
        Token {
            offset: 0,
            len: byte as u32,
        }
    }

    #[inline]
    pub const fn m(offset: u32, len: u32) -> Token {
        Token { offset, len }
    }

    #[inline]
    pub const fn is_literal(&self) -> bool {
        self.offset == 0
    }

    #[inline]
    pub const fn literal_byte(&self) -> Option<u8> {
        if self.offset == 0 {
            Some(self.len as u8)
        } else {
            None
        }
    }
}
