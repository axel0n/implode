//! Huffman coding for literals (chunk v7+).
//!
//! This module provides a fast canonical Huffman coder for literal bytes. Unlike rANS,
//! Huffman decoding is a single table lookup per symbol (plus a bit-refill), which is
//! significantly cheaper for near-uniform distributions such as literals. The intended
//! use is the literal stream only; flags, offsets and lengths stay on rANS.
//!
//! # Design
//!
//! * **Canonical, LSB-first** codes so the decoder never needs the tree, only a
//!   code-length table. Bit order matches [`crate::entropy::rans::BitWriter`], so the
//!   existing bit plumbing is reused unchanged.
//! * **Length-limited to [`MAX_CODE_LEN`] bits** using the zlib overflow-repair loop, so
//!   a pathological histogram can never produce a code wider than a `u32` can hold (and
//!   the fast table stays small).
//! * **Fast decode table**: a `1 << min(max_len, 12)` direct lookup resolves codes up to
//!   the table width in one indexed load; longer codes fall back to a canonical scan.
//!
//! Everything here is deterministic: the same histogram always yields byte-identical
//! output.

use crate::entropy::rans::BitWriter;
use crate::{Error, Result};
use std::collections::BinaryHeap;

/// Maximum code length in bits. Both a hard upper bound for the repair loop and the
/// width the fast table is allowed to leave unresolved.
pub const MAX_CODE_LEN: u32 = 16;

/// A canonical Huffman code: `len` low bits of `code` (LSB-first on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HuffmanCode {
    pub code: u32,
    pub len: u32,
}

/// Arena node for Huffman tree construction: no per-node heap allocation, which matters
/// because a chunk builds one tree per literal context (up to 256) plus offset contexts.
#[derive(Clone, Copy)]
struct ArenaNode {
    freq: u64,
    /// Symbol for a leaf, `-1` for an internal node.
    sym: i32,
    left: i32,
    right: i32,
}

/// Min-heap item over arena indices: smallest frequency first, ties broken by the arena
/// index so equal frequencies never depend on heap internals (determinism).
#[derive(Clone, Copy)]
struct HeapItem {
    freq: u64,
    idx: usize,
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .freq
            .cmp(&self.freq)
            .then_with(|| other.idx.cmp(&self.idx))
    }
}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Eq for HeapItem {}
impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.freq == other.freq && self.idx == other.idx
    }
}

/// Compute raw (unlimited) Huffman code lengths from a frequency table.
///
/// Symbols with zero frequency get length 0.
pub(crate) fn raw_code_lengths(freqs: &[u32; 256]) -> [u32; 256] {
    let mut nodes: Vec<ArenaNode> = Vec::with_capacity(512);
    let mut heap: BinaryHeap<HeapItem> = BinaryHeap::with_capacity(256);

    for (sym, &freq) in freqs.iter().enumerate() {
        if freq > 0 {
            nodes.push(ArenaNode {
                freq: freq as u64,
                sym: sym as i32,
                left: -1,
                right: -1,
            });
            heap.push(HeapItem {
                freq: freq as u64,
                idx: nodes.len() - 1,
            });
        }
    }

    let mut lengths = [0u32; 256];

    // Zero used symbols: nothing to code.
    if nodes.is_empty() {
        return lengths;
    }
    // A single used symbol gets a 1-bit code so the stream stays unambiguous.
    if nodes.len() == 1 {
        lengths[nodes[0].sym as usize] = 1;
        return lengths;
    }

    while heap.len() > 1 {
        let a = heap.pop().unwrap();
        let b = heap.pop().unwrap();
        let freq = nodes[a.idx].freq + nodes[b.idx].freq;
        nodes.push(ArenaNode {
            freq,
            sym: -1,
            left: a.idx as i32,
            right: b.idx as i32,
        });
        heap.push(HeapItem {
            freq,
            idx: nodes.len() - 1,
        });
    }

    let root = heap.pop().unwrap().idx;
    // Iterative depth walk; a 256-leaf tree cannot recurse dangerously, but an explicit
    // stack keeps this panic-free on adversarial input.
    let mut stack: Vec<(usize, u32)> = vec![(root, 0)];
    while let Some((idx, depth)) = stack.pop() {
        let node = nodes[idx];
        if node.sym >= 0 {
            lengths[node.sym as usize] = depth.max(1);
        } else {
            stack.push((node.left as usize, depth + 1));
            stack.push((node.right as usize, depth + 1));
        }
    }

    lengths
}

/// Limit code lengths to [`MAX_CODE_LEN`], preserving the prefix-free property.
///
/// Standard zlib overflow repair: clamp every over-long code to the limit, then move
/// codes down a level until the count of clamped codes is absorbed. The code-length
/// multiset (and therefore the Kraft sum) is preserved, so the result is still a valid
/// prefix code. Lengths are finally reassigned to symbols in increasing-frequency order
/// (rarest code = longest), which is deterministic and canonical.
fn limit_lengths(freqs: &[u32; 256], lengths: &mut [u32; 256]) {
    let mut max_seen = 0u32;
    for &l in lengths.iter() {
        max_seen = max_seen.max(l);
    }
    if max_seen <= MAX_CODE_LEN {
        return;
    }

    let mut overflow = 0u32;
    for l in lengths.iter_mut() {
        if *l > MAX_CODE_LEN {
            *l = MAX_CODE_LEN;
            overflow += 1;
        }
    }
    // The Huffman tree guarantees an even number of over-long leaves.
    debug_assert!(overflow.is_multiple_of(2), "huffman overflow must be even");
    overflow &= !1;

    let max = MAX_CODE_LEN as usize;
    let mut bl_count = [0u32; (MAX_CODE_LEN as usize) + 1];
    for &l in lengths.iter() {
        if l > 0 {
            bl_count[l as usize] += 1;
        }
    }

    while overflow > 0 {
        let mut bits = max - 1;
        while bits > 0 && bl_count[bits] == 0 {
            bits -= 1;
        }
        if bits == 0 {
            break;
        }
        bl_count[bits] -= 1;
        bl_count[bits + 1] += 2;
        bl_count[max] -= 1;
        overflow -= 2;
    }

    // Reassign: rarest symbol gets the longest code.
    let mut syms: Vec<usize> = (0..256).filter(|&s| freqs[s] > 0).collect();
    syms.sort_by(|&a, &b| freqs[a].cmp(&freqs[b]).then_with(|| a.cmp(&b)));

    let mut new_lengths = [0u32; 256];
    let mut idx = 0usize;
    for len in (1..=MAX_CODE_LEN).rev() {
        for _ in 0..bl_count[len as usize] {
            if idx < syms.len() {
                new_lengths[syms[idx]] = len;
                idx += 1;
            }
        }
    }
    // Any leftover symbols (shouldn't happen) get the longest allowed length.
    while idx < syms.len() {
        new_lengths[syms[idx]] = MAX_CODE_LEN;
        idx += 1;
    }
    *lengths = new_lengths;
}

/// Assign canonical codes from a length table, validating that the lengths describe a
/// complete, prefix-free code. Returns `None` if a level overflows (more codes than
/// `2^len` slots), which would silently alias two symbols onto the same bit pattern.
fn canonical_from_lengths(lengths: &[u32; 256]) -> Option<[(u32, u32); 256]> {
    let mut bl_count = [0u32; (MAX_CODE_LEN as usize) + 1];
    for &l in lengths.iter() {
        if l > 0 {
            if l > MAX_CODE_LEN {
                return None;
            }
            bl_count[l as usize] += 1;
        }
    }
    let mut next_code = [0u32; (MAX_CODE_LEN as usize) + 1];
    let mut code = 0u32;
    for len in 1..=MAX_CODE_LEN {
        code = (code + bl_count[(len - 1) as usize]) << 1;
        // A level with more codes than it has slots cannot be prefix-free.
        if bl_count[len as usize] > 0 && code + bl_count[len as usize] > (1u32 << len) {
            return None;
        }
        next_code[len as usize] = code;
    }

    let mut codes = [(0u32, 0u32); 256];
    for (sym, &len) in lengths.iter().enumerate() {
        if len > 0 {
            codes[sym] = (next_code[len as usize], len);
            next_code[len as usize] += 1;
        }
    }
    Some(codes)
}

/// Balanced fallback: every used symbol gets `ceil(log2(used))` bits. Always a valid
/// prefix code, only used when the length-limited repair cannot produce one (extreme
/// histograms where the optimal code would exceed [`MAX_CODE_LEN`] anyway).
fn balanced_lengths(freqs: &[u32; 256]) -> [u32; 256] {
    let used = freqs.iter().filter(|&&f| f > 0).count().max(1);
    let mut d = 1u32;
    while (1usize << d) < used {
        d += 1;
    }
    let mut lengths = [0u32; 256];
    for (sym, &f) in freqs.iter().enumerate() {
        if f > 0 {
            lengths[sym] = d;
        }
    }
    lengths
}

/// Build canonical Huffman codes from a frequency table.
///
/// Returns `(codes, max_code_len)`. `codes[sym].len == 0` means the symbol is not in the
/// alphabet and must not appear in the input.
pub fn build_huffman_codes(freqs: &[u32; 256]) -> ([(u32, u32); 256], u32) {
    let raw = raw_code_lengths(freqs);
    let raw_max = raw.iter().copied().max().unwrap_or(0);
    if raw_max <= MAX_CODE_LEN {
        if let Some(codes) = canonical_from_lengths(&raw) {
            return (codes, raw_max);
        }
    }

    // Optimal code exceeds the limit (or the raw build was somehow degenerate): try the
    // length-limited repair, and only fall back to a balanced code if even that fails
    // validation.
    let mut limited = raw;
    limit_lengths(freqs, &mut limited);
    if let Some(codes) = canonical_from_lengths(&limited) {
        let max_len = limited.iter().copied().max().unwrap_or(0);
        return (codes, max_len);
    }

    let balanced = balanced_lengths(freqs);
    let codes =
        canonical_from_lengths(&balanced).expect("balanced lengths are always a valid prefix code");
    (codes, balanced.iter().copied().max().unwrap_or(0))
}

/// Reverse the low `n` bits of `x`. Used so code bits line up with the LSB-first
/// [`BitWriter`] / [`BitReader`].
#[inline]
fn reverse_bits(mut x: u32, n: u32) -> u32 {
    let mut rev = 0u32;
    for _ in 0..n {
        rev = (rev << 1) | (x & 1);
        x >>= 1;
    }
    rev
}

/// Huffman codec for a single chunk's literal alphabet.
#[derive(Debug, Clone)]
pub struct HuffmanCodec {
    /// Bit-reversed canonical code per symbol, ready for LSB-first writing.
    enc: [(u32, u32); 256],
    /// Fast decode table indexed by `fast_bits` low bits. Entry `0` = miss; otherwise
    /// `(symbol << 8) | len`, so a whole entry is one `u16` (cache-friendly).
    fast: Vec<u16>,
    /// Width of the fast table: `min(max_len, MAX_FAST_BITS)`. Codes up to this length
    /// resolve in one lookup; anything longer takes the canonical slow path.
    fast_bits: u32,
    max_len: u32,
    /// Number of symbols with a non-zero code.
    used: u32,
}

/// Largest fast-table width. 12 bits = 4 KiB per context as `u16`, which fits L1 and
/// resolves all but pathologically long codes in a single lookup.
const MAX_FAST_BITS: u32 = 12;

/// Build the fast lookup table for canonical codes. Returns the table and its width.
fn build_fast_table(
    enc: &[(u32, u32); 256],
    codes: &[(u32, u32); 256],
    max_len: u32,
) -> (Vec<u16>, u32) {
    let fb = max_len.min(MAX_FAST_BITS);
    let mut fast = vec![0u16; 1usize << fb];
    for sym in 0..256 {
        let (_, len) = codes[sym];
        if len > 0 && len <= fb {
            let rev = enc[sym].0;
            let entry = ((sym as u16) << 8) | (len as u16);
            let fill = 1u32 << (fb - len);
            for i in 0..fill {
                fast[(rev | (i << len)) as usize] = entry;
            }
        }
    }
    (fast, fb)
}

impl HuffmanCodec {
    /// Build a codec from a symbol frequency table.
    pub fn new(freqs: &[u32; 256]) -> Self {
        let (codes, max_len) = build_huffman_codes(freqs);
        let mut enc = [(0u32, 0u32); 256];
        for sym in 0..256 {
            let (code, len) = codes[sym];
            if len > 0 {
                enc[sym] = (reverse_bits(code, len), len);
            }
        }
        let (fast, fast_bits) = build_fast_table(&enc, &codes, max_len);
        let used = codes.iter().filter(|(_, len)| *len > 0).count() as u32;
        Self {
            enc,
            fast,
            fast_bits,
            max_len,
            used,
        }
    }

    /// Number of symbols present in the alphabet.
    pub fn used_symbols(&self) -> u32 {
        self.used
    }

    /// Max code length in bits.
    pub fn max_len(&self) -> u32 {
        self.max_len
    }

    /// The canonical code length per symbol (0 = absent). This is the serialized form:
    /// the decoder rebuilds identical codes from it via [`HuffmanCodec::from_lengths`].
    pub fn lengths(&self) -> [u32; 256] {
        let mut l = [0u32; 256];
        for s in 0..256 {
            l[s] = self.enc[s].1;
        }
        l
    }

    /// Build a codec directly from code lengths (the inverse of [`Self::lengths`]).
    ///
    /// The caller is responsible for `lengths` describing a valid prefix code (it came
    /// from [`build_huffman_codes`]); the canonical assignment here is the same one
    /// `build_huffman_codes` performs, so encoder and decoder agree bit-for-bit.
    pub fn from_lengths(lengths: &[u32; 256]) -> Self {
        let mut bl_count = [0u32; (MAX_CODE_LEN as usize) + 1];
        for &l in lengths.iter() {
            if l > 0 {
                bl_count[l as usize] += 1;
            }
        }
        let mut next_code = [0u32; (MAX_CODE_LEN as usize) + 1];
        let mut code = 0u32;
        for len in 1..=MAX_CODE_LEN {
            code = (code + bl_count[(len - 1) as usize]) << 1;
            next_code[len as usize] = code;
        }

        let mut codes = [(0u32, 0u32); 256];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                codes[sym] = (next_code[len as usize], len);
                next_code[len as usize] += 1;
            }
        }

        let mut enc = [(0u32, 0u32); 256];
        for sym in 0..256 {
            let (c, len) = codes[sym];
            if len > 0 {
                enc[sym] = (reverse_bits(c, len), len);
            }
        }
        let max_len = lengths.iter().copied().max().unwrap_or(0);
        let (fast, fast_bits) = build_fast_table(&enc, &codes, max_len);
        let used = codes.iter().filter(|(_, len)| *len > 0).count() as u32;
        Self {
            enc,
            fast,
            fast_bits,
            max_len,
            used,
        }
    }

    /// Write one symbol into an in-progress bit stream. Errors if the symbol is absent
    /// from this codec's alphabet.
    #[inline]
    pub fn encode_into(&self, w: &mut BitWriter, b: u8) -> Result<()> {
        let (code, len) = self.enc[b as usize];
        if len == 0 {
            return Err(Error::CorruptStream(format!(
                "huffman: symbol {b} not in literal alphabet"
            )));
        }
        w.put(code, len);
        Ok(())
    }

    /// Decode one symbol from a Huffman bit stream.
    #[inline]
    pub fn decode_one(&self, r: &mut HuffmanBitReader) -> Result<u8> {
        r.ensure(self.fast_bits);
        let entry = self.fast[r.peek(self.fast_bits) as usize];
        if entry != 0 {
            let sym = (entry >> 8) as u8;
            let len = (entry & 0xFF) as u32;
            r.drop_bits(len);
            return Ok(sym);
        }
        // Slow path: a canonical code longer than `fast_bits` (rare; requires a very
        // skewed histogram to occur at all).
        for len in (self.fast_bits + 1)..=self.max_len {
            r.ensure(len);
            let v = r.peek(len);
            for sym in 0..256usize {
                let (c, l) = self.enc[sym];
                if l == len && c == v {
                    r.drop_bits(len);
                    return Ok(sym as u8);
                }
            }
        }
        Err(Error::CorruptStream(
            "huffman: no code matched the bit stream".into(),
        ))
    }

    /// Encode `data` into a bit payload. Symbols absent from the alphabet are an error
    /// (the caller must have built the codec from this exact data).
    pub fn encode(&self, data: &[u8]) -> Result<Vec<u8>> {
        let mut w = BitWriter::new();
        for &b in data {
            self.encode_into(&mut w, b)?;
        }
        Ok(w.finish())
    }

    /// Decode exactly `n` symbols from `payload`.
    ///
    /// The reader yields zero bits past the end, so no trailing padding is needed: the
    /// loop stops after `n` symbols and never consults the extra bits.
    pub fn decode(&self, payload: &[u8], n: usize) -> Result<Vec<u8>> {
        let mut r = HuffmanBitReader::new(payload);
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.decode_one(&mut r)?);
        }
        Ok(out)
    }
}

/// A fast LSB-first bit reader for Huffman decoding: a 64-bit accumulator refilled a
/// byte at a time. Reads past the end return zero bits, so no trailing padding is needed
/// (the caller stops after a known symbol count).
#[derive(Debug, Clone)]
pub struct HuffmanBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    nbits: u32,
}

impl<'a> HuffmanBitReader<'a> {
    /// A reader over `data`.
    pub fn new(data: &'a [u8]) -> Self {
        HuffmanBitReader {
            data,
            pos: 0,
            buf: 0,
            nbits: 0,
        }
    }

    /// Refill until at least `need` (<= 32) bits are buffered.
    #[inline(always)]
    fn ensure(&mut self, need: u32) {
        while self.nbits < need {
            let b = if self.pos < self.data.len() {
                self.data[self.pos]
            } else {
                0
            };
            self.pos += 1;
            self.buf |= (b as u64) << self.nbits;
            self.nbits += 8;
        }
    }

    /// Low `n` buffered bits (valid after `ensure(n)`).
    #[inline(always)]
    fn peek(&self, n: u32) -> u32 {
        (self.buf as u32) & (if n == 32 { u32::MAX } else { (1u32 << n) - 1 })
    }

    /// Consume `n` buffered bits.
    #[inline(always)]
    fn drop_bits(&mut self, n: u32) {
        self.buf >>= n;
        self.nbits -= n;
    }
}

/// Bits resolved in one dual-table lookup.
const DUAL_BITS: u32 = 10;

/// Multi-symbol Huffman decoder: one `DUAL_BITS`-wide table lookup resolves **up to two
/// symbols** when their combined code length fits, which roughly halves the per-symbol
/// cost for small alphabets (flags, lengths) versus [`HuffmanCodec::decode_one`].
///
/// Entry layout (`u32`): `sym1 | len1<<8 | sym2<<16 | len2<<24`; `len2 == 0` means the
/// entry yields one symbol only. Codes longer than [`DUAL_BITS`] miss the table and fall
/// back to the single-symbol path.
#[derive(Debug, Clone)]
pub struct HuffmanDual {
    table: Vec<u32>,
    bits: u32,
    max_len: u32,
    enc: [(u32, u32); 256],
}

impl HuffmanDual {
    /// Build the dual table from a single-symbol codec.
    pub fn new(codec: &HuffmanCodec) -> Self {
        let max_len = codec.max_len;
        let bits = max_len.clamp(1, DUAL_BITS);
        let size = 1usize << bits;
        let mut table = vec![0u32; size];

        // Pass 1: first symbol per index (fill every suffix of each short code).
        for sym in 0..256 {
            let (rev, len) = codec.enc[sym];
            if len > 0 && len <= bits {
                let entry = sym as u32 | (len << 8);
                let fill = 1u32 << (bits - len);
                for i in 0..fill {
                    table[(rev | (i << len)) as usize] = entry;
                }
            }
        }

        // Pass 2: second symbol from the remaining bits, when a whole code fits.
        for idx in 0..size {
            let e = table[idx];
            let len1 = (e >> 8) & 0xF;
            if len1 == 0 {
                continue;
            }
            let avail = bits - len1;
            if avail == 0 {
                continue;
            }
            let remaining = (idx as u32) >> len1;
            for sym in 0..256 {
                let (rev, len) = codec.enc[sym];
                if len > 0 && len <= avail {
                    let mask = (1u32 << len) - 1;
                    if (remaining & mask) == rev {
                        table[idx] = e | ((sym as u32) << 16) | (len << 24);
                        break;
                    }
                }
            }
        }

        HuffmanDual {
            table,
            bits,
            max_len,
            enc: codec.enc,
        }
    }

    /// Decode one symbol, or two when the table resolves a pair. Returns `(first, second)`
    /// where `second` is `None` when only one symbol was resolved.
    #[inline]
    pub fn decode_pair(&self, r: &mut HuffmanBitReader) -> Result<(u8, Option<u8>)> {
        r.ensure(self.bits);
        let e = self.table[r.peek(self.bits) as usize];
        let len1 = (e >> 8) & 0xF;
        if len1 == 0 {
            // Code longer than the table width: single-symbol canonical fallback.
            for len in (self.bits + 1)..=self.max_len {
                r.ensure(len);
                let v = r.peek(len);
                for sym in 0..256usize {
                    let (c, l) = self.enc[sym];
                    if l == len && c == v {
                        r.drop_bits(len);
                        return Ok((sym as u8, None));
                    }
                }
            }
            return Err(Error::CorruptStream("huffman: no code matched".into()));
        }
        let len2 = (e >> 24) & 0xF;
        if len2 != 0 {
            let s1 = (e & 0xFF) as u8;
            let s2 = ((e >> 16) & 0xFF) as u8;
            r.drop_bits(len1 + len2);
            Ok((s1, Some(s2)))
        } else {
            r.drop_bits(len1);
            Ok(((e & 0xFF) as u8, None))
        }
    }
}

/// Exact Huffman stream length in bytes for the given codecs and per-context histograms:
/// `ceil(Σ count·len / 8)`. Lets the encoder decide rANS-vs-Huffman by size *without*
/// encoding the Huffman stream first (only the winner is encoded), which keeps encode
/// time near neutral.
pub fn huffman_stream_len(codecs: &[HuffmanCodec], hists: &[[u32; 256]]) -> usize {
    let mut bits: u64 = 0;
    for (c, h) in codecs.iter().zip(hists.iter()) {
        let l = c.lengths();
        for s in 0..256 {
            let cnt = h[s] as u64;
            if cnt != 0 {
                bits += cnt * l[s] as u64;
            }
        }
    }
    bits.div_ceil(8) as usize
}

/// Serialize a per-context codec list: per context, `varint(n_used)` followed by
/// `(varint(sym delta), byte length)` pairs in symbol order. Zero-bit (absent) symbols
/// are skipped, so a sparse context costs a handful of bytes instead of 256. The context
/// count is *not* stored here — the chunk header already carries `n_ctx`.
pub fn serialize_tables(codecs: &[HuffmanCodec], out: &mut Vec<u8>) {
    for c in codecs {
        let lengths = c.lengths();
        let used: Vec<(u32, u32)> = (0..256)
            .filter_map(|s| {
                if lengths[s] > 0 {
                    Some((s as u32, lengths[s]))
                } else {
                    None
                }
            })
            .collect();
        crate::entropy::rans::put_varint(out, used.len() as u64);
        let mut last: i64 = -1;
        for (sym, len) in used {
            crate::entropy::rans::put_varint(out, (sym as i64 - last - 1) as u64);
            out.push(len as u8);
            last = sym as i64;
        }
    }
}

/// Inverse of [`serialize_tables`] for exactly `n_ctx` contexts. Returns the codecs and
/// the unread tail.
pub fn deserialize_tables(data: &[u8], n_ctx: usize) -> Result<(Vec<HuffmanCodec>, &[u8])> {
    let mut p = data;
    let mut codecs = Vec::with_capacity(n_ctx);
    for _ in 0..n_ctx {
        let n_used = crate::entropy::rans::get_varint(&mut p)? as usize;
        let mut lengths = [0u32; 256];
        let mut last: i64 = -1;
        for _ in 0..n_used {
            let delta = crate::entropy::rans::get_varint(&mut p)? as i64;
            let sym = last + 1 + delta;
            if !(0..256).contains(&sym) {
                return Err(Error::CorruptStream(
                    "huffman table symbol out of range".into(),
                ));
            }
            if p.is_empty() {
                return Err(Error::CorruptStream("huffman table truncated".into()));
            }
            let len = p[0] as u32;
            p = &p[1..];
            if len == 0 || len > MAX_CODE_LEN {
                return Err(Error::CorruptStream(
                    "huffman code length out of range".into(),
                ));
            }
            lengths[sym as usize] = len;
            last = sym;
        }
        codecs.push(HuffmanCodec::from_lengths(&lengths));
    }
    Ok((codecs, p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(freqs: &[u32; 256], data: &[u8]) {
        let codec = HuffmanCodec::new(freqs);
        let payload = codec.encode(data).unwrap();
        let out = codec.decode(&payload, data.len()).unwrap();
        assert_eq!(out, data, "huffman round trip mismatch");
    }

    #[test]
    fn uniform_alphabet_round_trips() {
        let mut freqs = [0u32; 256];
        for f in freqs.iter_mut() {
            *f = 1;
        }
        let data: Vec<u8> = (0..=255u8).collect();
        round_trip(&freqs, &data);
    }

    #[test]
    fn skewed_alphabet_round_trips() {
        let mut freqs = [0u32; 256];
        freqs[b'a' as usize] = 1000;
        freqs[b'b' as usize] = 500;
        freqs[b'c' as usize] = 10;
        freqs[b'\n' as usize] = 1;
        let mut data = Vec::new();
        for _ in 0..1000 {
            data.push(b'a');
        }
        for _ in 0..500 {
            data.push(b'b');
        }
        for _ in 0..10 {
            data.push(b'c');
        }
        data.push(b'\n');
        round_trip(&freqs, &data);
    }

    #[test]
    fn single_symbol_alphabet_round_trips() {
        let mut freqs = [0u32; 256];
        freqs[7] = 50;
        let data = vec![7u8; 50];
        round_trip(&freqs, &data);
    }

    #[test]
    fn length_limit_is_respected() {
        // A Fibonacci-like histogram drives raw lengths well past 16.
        let mut freqs = [0u32; 256];
        let mut a = 1u32;
        let mut b = 1u32;
        for i in 0..40usize {
            freqs[i] = a;
            let c = a.saturating_add(b);
            a = b;
            b = c;
        }
        let (codes, max_len) = build_huffman_codes(&freqs);
        assert!(max_len <= MAX_CODE_LEN, "max_len {max_len} exceeds limit");
        // Every used symbol still has a code.
        for i in 0..40 {
            assert!(codes[i].1 > 0, "symbol {i} lost its code");
        }
        // Round trip under the limited code.
        let data: Vec<u8> = (0..40u8).collect();
        round_trip(&freqs, &data);
    }

    #[test]
    fn encode_rejects_unknown_symbol() {
        let mut freqs = [0u32; 256];
        freqs[1] = 10;
        let codec = HuffmanCodec::new(&freqs);
        assert!(codec.encode(&[2]).is_err());
    }

    #[test]
    fn dual_decoder_round_trips() {
        // Skewed 8-symbol alphabet like the flag stream.
        let mut freqs = [0u32; 256];
        for (i, w) in [60u32, 22, 8, 5, 3, 1, 1, 1].iter().enumerate() {
            freqs[i] = *w;
        }
        let codec = HuffmanCodec::new(&freqs);
        let dual = HuffmanDual::new(&codec);
        // A long stream that exercises pairs and singletons.
        let mut data = Vec::new();
        let mut x: u32 = 12345;
        for _ in 0..5000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push((x % 8) as u8);
        }
        let mut w = BitWriter::new();
        for &b in &data {
            codec.encode_into(&mut w, b).unwrap();
        }
        let payload = w.finish();
        let mut r = HuffmanBitReader::new(&payload);
        let mut got = Vec::with_capacity(data.len());
        while got.len() < data.len() {
            let (a, b) = dual.decode_pair(&mut r).unwrap();
            got.push(a);
            if let Some(b) = b {
                got.push(b);
            }
        }
        assert_eq!(got, data, "dual decode mismatch");
    }

    #[test]
    fn table_serialization_round_trips() {
        let mut freqs_a = [0u32; 256];
        freqs_a[b'a' as usize] = 90;
        freqs_a[b'b' as usize] = 7;
        freqs_a[b'c' as usize] = 3;
        let mut freqs_b = [0u32; 256];
        freqs_b[b'a' as usize] = 1;
        freqs_b[b'b' as usize] = 90;
        freqs_b[b'c' as usize] = 9;
        let codecs = vec![
            HuffmanCodec::new(&freqs_a),
            HuffmanCodec::new(&freqs_b),
            HuffmanCodec::new(&[0u32; 256]), // empty context
        ];

        let mut buf = Vec::new();
        serialize_tables(&codecs, &mut buf);
        let (back, rest) = deserialize_tables(&buf, codecs.len()).unwrap();
        assert!(rest.is_empty());
        assert_eq!(back.len(), 3);
        for (a, b) in codecs.iter().zip(back.iter()) {
            assert_eq!(a.lengths(), b.lengths());
        }

        // A per-context interleaved round trip through the rebuilt codecs.
        let data = b"aabbaaacbaabcabbaa";
        let ctx: [usize; 18] = [0, 1, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 1, 1, 0, 0];
        let mut w = BitWriter::new();
        for (i, &byte) in data.iter().enumerate() {
            codecs[ctx[i]].encode_into(&mut w, byte).unwrap();
        }
        let payload = w.finish();
        let mut r = HuffmanBitReader::new(&payload);
        for (i, &byte) in data.iter().enumerate() {
            assert_eq!(back[ctx[i]].decode_one(&mut r).unwrap(), byte);
        }
    }

    #[test]
    fn codes_are_prefix_free() {
        let mut freqs = [0u32; 256];
        for (i, f) in freqs.iter_mut().enumerate() {
            *f = ((i * 37) % 53 + 1) as u32;
        }
        let (codes, _) = build_huffman_codes(&freqs);
        // No code is a prefix of another (MSB-first canonical form).
        for a in 0..256 {
            if codes[a].1 == 0 {
                continue;
            }
            for b in 0..256 {
                if a == b || codes[b].1 == 0 || codes[b].1 < codes[a].1 {
                    continue;
                }
                let shifted = codes[b].0 >> (codes[b].1 - codes[a].1);
                assert_ne!(shifted, codes[a].0, "code {a} prefixes code {b}");
            }
        }
    }
}
