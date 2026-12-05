//! The quote behind the format-3 checksum seed (see [`crate::checksum`]).

/// Wording is part of the format: changing a single byte changes every checksum.
pub const QUOTE: &str = "20 years from now, you will be more disappointed by the things you didn't do then by the things you did";
