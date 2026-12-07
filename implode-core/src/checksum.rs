use std::hash::Hasher;
use std::sync::LazyLock;

const LEGACY_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

static QUOTE_SEED: LazyLock<u64> =
    LazyLock::new(|| xxh64_seeded(0, crate::quote::QUOTE.as_bytes()));

pub fn seed_for(version: u16) -> u64 {
    if version >= 3 {
        *QUOTE_SEED
    } else {
        LEGACY_SEED
    }
}

#[inline]
pub fn xxh64(data: &[u8]) -> u64 {
    xxh64_seeded(LEGACY_SEED, data)
}

#[inline]
pub fn xxh64_seeded(seed: u64, data: &[u8]) -> u64 {
    let mut h = twox_hash::XxHash64::with_seed(seed);
    h.write(data);
    h.finish()
}

#[derive(Debug, Clone)]
pub struct Xxh64 {
    inner: twox_hash::XxHash64,
}

impl Xxh64 {
    pub fn new() -> Xxh64 {
        Xxh64::with_seed(LEGACY_SEED)
    }

    pub fn with_seed(seed: u64) -> Xxh64 {
        Xxh64 {
            inner: twox_hash::XxHash64::with_seed(seed),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.write(data);
    }

    pub fn finish(&self) -> u64 {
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
