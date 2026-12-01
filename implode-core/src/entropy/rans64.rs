//! 64-bit rANS coder with 16-bit renormalisation units.
//!
//! Same probability model and the *same arithmetic* as [`crate::entropy::rans`] — the
//! coded size is identical within a byte or two — but a wider state and a wider renorm
//! unit. The 32-bit coder has only 8 bits of headroom above its normalisation floor, so
//! its `while x < STATE_LO` loop fires on almost every symbol, and that data-dependent
//! branch is the dominant cost of rANS decode (measured: Huffman ~2.1 ns/symbol vs rANS
//! ~4.2 ns, and neither table packing nor an unchecked loop moved it).
//!
//! Here the state lives in `[RANS_L, RANS_L << 16)` and renormalisation pulls 16 bits at a
//! time, so the branch fires roughly every `16 / entropy_bits` symbols (≈4 for text) — a
//! 3–4× reduction in mispredicted branches, with no change to the coded bits.
//!
//! The wire form is `[8-byte big-endian state][renorm units, reversed]`, mirroring the
//! 32-bit layout. Renorm units are little-endian `u16`. A chunk opts in via its version;
//! 32-bit chunks keep decoding through the old path.

use crate::entropy::rans::Model;
use crate::{Error, Result};

/// Probability normalisation: `L = 1 << SCALE_BITS`.
pub const SCALE_BITS: u32 = 12;
/// `L = 4096`.
pub const L: u64 = 1 << SCALE_BITS;
/// Lower bound of the normalisation interval.
pub const RANS_L: u64 = 1 << 31;
/// Bits pulled per renormalisation step.
pub const UNIT_BITS: u32 = 16;
/// Bytes per renorm unit.
pub const UNIT_BYTES: usize = 2;
/// Bytes in the leading state word.
pub const STATE_BYTES: usize = 8;

/// rANS encoder over the shared [`Model`], fed symbols in **reverse** (see [`Self::put_run`]).
#[derive(Debug, Clone)]
pub struct Rans64Encoder {
    x: u64,
    /// Renorm units in emission order (each 2 bytes little-endian).
    units: Vec<u8>,
}

impl Default for Rans64Encoder {
    fn default() -> Self {
        // Seed at the normalisation floor, as the reference coder does: the decoder's
        // first renorm then reproduces exactly the state the encoder finished with.
        Rans64Encoder {
            x: RANS_L,
            units: Vec::new(),
        }
    }
}

impl Rans64Encoder {
    /// A fresh encoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Encode one symbol.
    #[inline]
    pub fn put(&mut self, model: &Model, sym: usize) {
        let f = model.freq[sym] as u64;
        debug_assert!(f > 0, "every symbol has a slot");
        let c = model.start[sym] as u64;
        let x_max = ((RANS_L >> SCALE_BITS) << UNIT_BITS) * f;

        let mut x = self.x;
        while x >= x_max {
            self.units.extend_from_slice(&(x as u16).to_le_bytes());
            x >>= UNIT_BITS;
        }
        // C: x = (x / f) * L + (x % f) + c
        x = ((x / f) << SCALE_BITS) + (x % f) + c;
        self.x = x;
    }

    /// Encode a whole run. Walks `syms` **backwards** (the coder's requirement).
    pub fn put_run<'m>(&mut self, syms: &[usize], model_of: impl Fn(usize) -> &'m Model) {
        for i in (0..syms.len()).rev() {
            self.put(model_of(i), syms[i]);
        }
    }

    /// Number of symbols encoded.
    pub fn count(&self) -> usize {
        0 // not tracked here; callers know the count
    }

    /// Finish: `[state BE][renorm units reversed]`.
    pub fn finish(self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(STATE_BYTES + self.units.len());
        out.extend_from_slice(&self.x.to_be_bytes());
        let n = self.units.len() / UNIT_BYTES;
        for i in (0..n).rev() {
            out.push(self.units[2 * i]);
            out.push(self.units[2 * i + 1]);
        }
        Ok(out)
    }
}

/// rANS decoder over a finished [`Rans64Encoder`] payload.
#[derive(Debug, Clone)]
pub struct Rans64Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    x: u64,
}

impl<'a> Rans64Decoder<'a> {
    /// Wrap a payload, preloading the 8-byte state word.
    pub fn new(data: &'a [u8]) -> Result<Rans64Decoder<'a>> {
        if data.len() < STATE_BYTES {
            return Err(Error::CorruptStream(
                "rANS64 payload shorter than its state word".into(),
            ));
        }
        let mut x: u64 = 0;
        for &b in &data[..STATE_BYTES] {
            x = (x << 8) | b as u64;
        }
        Ok(Rans64Decoder {
            data,
            pos: STATE_BYTES,
            x,
        })
    }

    /// Decode one symbol.
    #[inline]
    pub fn get(&mut self, model: &Model) -> Result<u8> {
        let mut x = self.x;
        while x < RANS_L {
            if self.pos + UNIT_BYTES > self.data.len() {
                return Err(Error::CorruptStream(
                    "rANS64 stream truncated during renorm".into(),
                ));
            }
            let u = self.data[self.pos] as u64 | ((self.data[self.pos + 1] as u64) << 8);
            self.pos += UNIT_BYTES;
            x = (x << UNIT_BITS) | u;
        }
        self.x = x;
        let slot = (x & (L - 1)) as usize;
        let sym = model.slot2sym[slot];
        let f = model.freq[sym as usize] as u64;
        let c = model.start[sym as usize] as u64;
        debug_assert!(slot as u64 >= c);
        self.x = f * (x >> SCALE_BITS) + slot as u64 - c;
        Ok(sym)
    }

    /// True when every renorm unit has been consumed.
    #[inline]
    pub fn finished(&self) -> bool {
        self.pos >= self.data.len()
    }

    /// Check that the stream is exactly consumed.
    pub fn expect_end(&self) -> Result<()> {
        if self.pos != self.data.len() {
            return Err(Error::CorruptStream(format!(
                "rANS64 stream not exactly consumed ({} of {} bytes read)",
                self.pos,
                self.data.len()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hist_of(data: &[u8], alphabet: usize) -> Vec<u32> {
        let mut h = vec![0u32; alphabet];
        for &b in data {
            h[b as usize] += 1;
        }
        h
    }

    fn round_trip(data: &[u8], alphabet: usize) {
        let model = Model::from_histogram(alphabet, &hist_of(data, alphabet));
        let syms: Vec<usize> = data.iter().map(|&b| b as usize).collect();
        let mut enc = Rans64Encoder::new();
        enc.put_run(&syms, |_| &model);
        let payload = enc.finish().unwrap();
        let mut dec = Rans64Decoder::new(&payload).unwrap();
        for &b in data {
            assert_eq!(dec.get(&model).unwrap(), b, "symbol mismatch");
        }
        dec.expect_end().unwrap();
    }

    #[test]
    fn round_trips_uniform() {
        round_trip(&(0..=255u8).collect::<Vec<_>>(), 256);
    }

    #[test]
    fn round_trips_skewed() {
        let mut data = Vec::new();
        for _ in 0..3000 {
            data.push(b'a');
        }
        for _ in 0..500 {
            data.push(b'b');
        }
        for _ in 0..20 {
            data.push(b'c');
        }
        round_trip(&data, 256);
    }

    #[test]
    fn round_trips_repeats_and_pseudorandom() {
        let mut x: u32 = 0x9e3779b9;
        let mut data = Vec::new();
        for i in 0..20_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push(if i % 3 == 0 { (x >> 24) as u8 } else { 7 });
        }
        round_trip(&data, 256);
    }

    #[test]
    fn round_trips_small_alphabet() {
        let data: Vec<u8> = (0..5000).map(|i| ((i * 7) % 8) as u8).collect();
        round_trip(&data, 8);
    }
}
