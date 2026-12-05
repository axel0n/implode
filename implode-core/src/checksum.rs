//! Checksums.
//!
//! v0.1 uses **xxHash64**. The requirements from the spec are: fast enough to run on
//! every chunk without showing up in the profile, and strong enough to catch the class
//! of bug we actually care about (a wrong offset, a dropped byte, a stale dictionary).
//!
//! Explicitly *not* used:
//!
//! * CRC32 — the spec calls it too weak, and it is right: CRC32 has trivial intentional
//!   collisions, so a corrupted chunk could pass verification.
//! * SHA-256 — ~10-20x slower, which for a 100 MB file is hundreds of milliseconds of
//!   pure overhead on every compress *and* decompress.
//!
//! xxHash64 detects single-byte and multi-byte corruption, transpositions and most
//! truncation accidents at roughly 10 GB/s, which is the right trade for a container
//! checksum. Voidex's encryption feature (out of scope for v0.1) would layer a real MAC
//! on top of this rather than replacing it.

use std::hash::Hasher;
use std::sync::LazyLock;

/// Seed for container checksums in format versions 1-2, and for dictionary
/// fingerprints in every version (they are stored in files, so it never moves).
const LEGACY_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// Seed for container checksums from format version 3: the hash of [`crate::quote::QUOTE`].
/// twox-hash 1.x has no const fn, hence the LazyLock.
static QUOTE_SEED: LazyLock<u64> =
    LazyLock::new(|| xxh64_seeded(0, crate::quote::QUOTE.as_bytes()));

/// Container checksum seed for a given format version.
pub fn seed_for(version: u16) -> u64 {
    if version >= 3 {
        *QUOTE_SEED
    } else {
        LEGACY_SEED
    }
}

/// xxHash64 of `data` with the legacy seed: dictionary fingerprints, not container checksums.
#[inline]
pub fn xxh64(data: &[u8]) -> u64 {
    xxh64_seeded(LEGACY_SEED, data)
}

/// xxHash64 of `data` with an explicit seed (see [`seed_for`]).
#[inline]
pub fn xxh64_seeded(seed: u64, data: &[u8]) -> u64 {
    let mut h = twox_hash::XxHash64::with_seed(seed);
    h.write(data);
    h.finish()
}

/// Rolling variant, for checksumming a stream in pieces without concatenating it.
#[derive(Debug, Clone)]
pub struct Xxh64 {
    inner: twox_hash::XxHash64,
}

impl Xxh64 {
    /// A fresh hasher with the legacy seed.
    pub fn new() -> Xxh64 {
        Xxh64::with_seed(LEGACY_SEED)
    }

    /// A fresh hasher with an explicit seed (see [`seed_for`]).
    pub fn with_seed(seed: u64) -> Xxh64 {
        Xxh64 {
            inner: twox_hash::XxHash64::with_seed(seed),
        }
    }

    /// Feed a slice.
    pub fn update(&mut self, data: &[u8]) {
        self.inner.write(data);
    }

    /// Final 64-bit digest.
    pub fn finish(&self) -> u64 {
        // `XxHash64::finish` takes `&self`, so no consuming is needed.
        self.inner.finish()
    }
}

impl Default for Xxh64 {
    fn default() -> Self {
        Xxh64::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_deterministic() {
        assert_eq!(xxh64(b"implode"), xxh64(b"implode"));
    }

    #[test]
    fn detects_single_byte_corruption() {
        let a = xxh64(b"the quick brown fox");
        let b = xxh64(b"the quick brown fix");
        assert_ne!(a, b);
    }

    #[test]
    fn detects_transposition() {
        assert_ne!(xxh64(b"abcd"), xxh64(b"abdc"));
        assert_ne!(xxh64(b"abcd"), xxh64(b"bcda"));
    }

    #[test]
    fn empty_input_is_stable() {
        assert_eq!(xxh64(b""), xxh64(b""));
        assert_ne!(xxh64(b""), xxh64(b"\0"));
    }

    #[test]
    fn rolling_matches_oneshot() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        for split in [0usize, 1, 3, 1024, 4999, 5000] {
            let mut h = Xxh64::new();
            h.update(&data[..split]);
            h.update(&data[split..]);
            assert_eq!(h.finish(), xxh64(&data), "split={split}");
        }
    }
}
