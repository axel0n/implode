//! tANS / FSE literal coder.
//!
//! This is the first FSE-class backend: a table-driven ANS coder with one state and a
//! per-context decode table. It reuses [`crate::entropy::rans::Model`]'s normalised
//! frequencies, so the wire tables are exactly the rANS model tables. Decode is one
//! table lookup, one bit read and one state update per symbol, rather than the adaptive
//! range coder's eight bit-tree steps.
//!
//! The encoder is deliberately simple: it finds the previous state for a symbol by a
//! binary search over that symbol's state block. A production version would use the
//! standard FSE `deltaNbBits`/`stateTable` pair; this keeps the prototype small enough
//! to validate the decode path and its real numbers first.

use crate::entropy::rans::{Model, PROB_TOTAL};

const TABLE_LOG: u32 = 12;
const TABLE_SIZE: usize = 1 << TABLE_LOG;

/// A decode table for one context. `new_state`/`nb_bits`/`symbol` are indexed by state.
pub struct FseTable {
    symbol: Vec<u8>,
    nb_bits: Vec<u8>,
    new_state: Vec<u16>,
    /// Per symbol: `(new_state, u)` sorted by `new_state`, for the encoder's search.
    ordered: Vec<Vec<(u16, u16)>>,
}

impl FseTable {
    pub fn new(model: &Model, table_log: u32) -> FseTable {
        assert!(table_log <= 12, "FSE prototype caps table log at 12");
        let l = 1usize << table_log;
        assert_eq!(l, PROB_TOTAL as usize, "FSE prototype uses the rANS table size");
        let alphabet = model.alphabet;
        let mut next = model.freq.clone();
        let mut symbol = vec![0u8; l];
        let mut nb_bits = vec![0u8; l];
        let mut new_state = vec![0u16; l];
        for (u, slot) in symbol.iter_mut().enumerate() {
            let s = model.slot2sym[u] as usize;
            let ns = next[s] as u32;
            next[s] += 1;
            let nb = table_log - (31 - ns.leading_zeros());
            *slot = s as u8;
            nb_bits[u] = nb as u8;
            new_state[u] = ((ns << nb) - l as u32) as u16;
        }
        assert!(alphabet <= 256);
        let mut ordered: Vec<Vec<(u16, u16)>> = vec![Vec::new(); alphabet];
        for s in 0..alphabet {
            let lo = model.start[s] as usize;
            let hi = lo + model.freq[s] as usize;
            ordered[s].reserve(hi - lo);
            for u in lo..hi {
                ordered[s].push((new_state[u], u as u16));
            }
            ordered[s].sort_unstable_by_key(|&(n, _)| n);
        }
        FseTable { symbol, nb_bits, new_state, ordered }
    }

    /// The previous state and the bits to emit for `symbol` when the next state is
    /// `target`. The ranges `[new_state[u], new_state[u] + 2^nb)` partition `0..L` for
    /// each symbol block.
    #[inline]
    fn encode_step(&self, symbol: u8, target: u16) -> (u16, u32, u8) {
        let s = symbol as usize;
        let target = target as usize;
        let block = &self.ordered[s];
        let idx = block.partition_point(|&(n, _)| (n as usize) <= target);
        debug_assert!(idx > 0);
        let (base, u) = block[idx - 1];
        let u = u as usize;
        let nb = self.nb_bits[u];
        debug_assert!(target >= base as usize && target < base as usize + (1 << nb));
        (u as u16, (target - base as usize) as u32, nb)
    }
}

/// Encode `symbols` in forward order; `table` selects the context table for symbol `i`.
/// The returned payload is `[u16 initial state][LSB-first bitstream]`.
pub fn encode<'a, F>(symbols: &[u8], table: F) -> Vec<u8>
where
    F: Fn(usize) -> &'a FseTable,
{
    let mut state = 0u16;
    let mut steps: Vec<(u32, u8)> = Vec::with_capacity(symbols.len());
    for i in (0..symbols.len()).rev() {
        let t = table(i);
        let (prev, bits, nb) = t.encode_step(symbols[i], state);
        steps.push((bits, nb));
        state = prev;
    }
    // Decode consumes steps in forward order, so the reverse-encoded chunks are written
    // back to front. Bits inside a chunk are LSB-first, matching `read_bits`.
    let mut out = Vec::with_capacity(2 + steps.len());
    out.extend_from_slice(&state.to_le_bytes());
    let mut acc = 0u64;
    let mut nbits = 0u32;
    for &(bits, nb) in steps.iter().rev() {
        acc |= (bits as u64) << nbits;
        nbits += nb as u32;
        while nbits >= 8 {
            out.push(acc as u8);
            acc >>= 8;
            nbits -= 8;
        }
    }
    if nbits > 0 {
        out.push(acc as u8);
    }
    out
}

/// Decode `n` symbols from an FSE payload. `table` selects the context table per symbol.
pub struct FseDecoder<'a> {
    data: &'a [u8],
    bit: usize,
    state: u16,
}

impl<'a> FseDecoder<'a> {
    pub fn new(data: &'a [u8]) -> crate::Result<FseDecoder<'a>> {
        if data.len() < 2 {
            return Err(crate::format_err("FSE stream is shorter than its state word"));
        }
        Ok(FseDecoder { data, bit: 16, state: u16::from_le_bytes([data[0], data[1]]) })
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> u16 {
        let mut v = 0u32;
        for i in 0..n {
            let byte = self.data.get(self.bit >> 3).copied().unwrap_or(0);
            let bit = (byte >> (self.bit & 7)) & 1;
            v |= (bit as u32) << i;
            self.bit += 1;
        }
        v as u16
    }

    #[inline]
    pub fn decode(&mut self, table: &FseTable) -> u8 {
        let u = self.state as usize;
        let s = table.symbol[u];
        let nb = table.nb_bits[u] as u32;
        self.state = table.new_state[u] + self.read_bits(nb);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(hist: &[u32]) -> Model {
        Model::from_histogram(hist.len(), hist)
    }

    #[test]
    fn fse_round_trips_skewed_and_uniform() {
        for hist in [vec![1000u32, 200, 30, 1, 1], vec![1u32; 64], vec![4096u32]] {
            let alphabet = hist.len();
            let m = model(&hist);
            let table = FseTable::new(&m, TABLE_LOG);
            let mut syms = Vec::new();
            let mut x = 123456789u32;
            for _ in 0..20_000 {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                syms.push((x as usize % alphabet) as u8);
            }
            let payload = encode(&syms, |_| &table);
            let mut dec = FseDecoder::new(&payload).expect("decode");
            let back: Vec<u8> = syms.iter().map(|_| dec.decode(&table)).collect();
            assert_eq!(back, syms);
        }
    }

    #[test]
    fn fse_state_ranges_partition_each_symbol_block() {
        let m = model(&[500, 300, 200, 100, 50, 25, 12, 6, 3, 1]);
        let t = FseTable::new(&m, TABLE_LOG);
        for s in 0..m.alphabet {
            let lo = m.start[s] as usize;
            let hi = lo + m.freq[s] as usize;
            let mut cov = vec![false; TABLE_SIZE];
            for u in lo..hi {
                let nb = t.nb_bits[u] as usize;
                let base = t.new_state[u] as usize;
                for b in 0..(1 << nb) {
                    assert!(base + b < TABLE_SIZE);
                    assert!(!cov[base + b], "state {base}+{b} covered twice for symbol {s}");
                    cov[base + b] = true;
                }
            }
            assert!(cov.iter().all(|&v| v), "symbol {s} does not cover every target state");
        }
    }
}
