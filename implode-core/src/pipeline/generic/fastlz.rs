//! Fast-decode chunk backend (`Backend::Fast`, `--fast-decode`).
//!
//! The parse is the same as every other backend; only the entropy stage differs. The
//! adaptive backends spend one binary range-coder decision per bit, which caps decode at
//! roughly LZMA speed. Here every symbol is one table lookup:
//!
//! * sequences are zstd-shaped `(literal run, match length, distance)`, with four
//!   move-to-front repeat distances;
//! * output is cut into blocks of about [`BLOCK_OUT`] bytes, each with its own tables;
//! * a block's literals are Huffman in four interleaved bit streams (four independent
//!   dependency chains for the CPU), or raw / one repeated byte. Each literal picks one
//!   of up to 16 tables by the previous literal of its stream (a clustered order-1
//!   context), which keeps the streams independent;
//! * literal-run, match-length and distance codes are Huffman, their extra bits raw, all
//!   in one bit stream.
//!
//! Codes are canonical, LSB-first and at most [`MAX_BITS`] long, so one lookup in a
//! 2 KiB table resolves any symbol.
//!
//! ```text
//! body   = varint(n_blocks) block*
//! block  = varint(n_lits) varint(n_seq) literals [sequences if n_seq > 0]
//! literals  = 0 raw:bytes | 1 huff: k:u8 [map: 256 nibbles if k > 1] table*k varint(len0..len3) s0 s1 s2 s3
//!           | 2 rle: byte
//! sequences = table(ll) table(ml) table(of) varint(len) bits
//! table  = last_symbol:u8, then 4-bit code lengths for symbols 0..=last (low nibble first)
//! ```

use super::{get_varint, put_varint, Reps, Seq};
use crate::entropy::rans::BitWriter;
use crate::{Error, Result};

/// Output bytes per block. Big enough that tables are noise, small enough that a block's
/// literals stay in L2 while its sequences run.
const BLOCK_OUT: usize = 512 << 10;
/// Longest Huffman code. 11 bits keeps every table at 2 KiB and lets one refill feed five
/// symbols.
const MAX_BITS: u32 = 11;
const TABLE: usize = 1 << MAX_BITS;
/// Repeat distances before the first match.
const REPS0: [u32; 4] = [1, 4, 8, 16];

const LIT_RAW: u8 = 0;
const LIT_HUFF: u8 = 1;
const LIT_RLE: u8 = 2;

// ----------------------------------------------------------------------------------------
// value codes: 0..16 are direct, then two codes per power of two plus `n - 1` extra bits
// ----------------------------------------------------------------------------------------

#[inline]
fn bucket(v: u32) -> (u8, u32) {
    if v < 16 {
        return (v as u8, 0);
    }
    let n = 31 - v.leading_zeros();
    ((16 + 2 * (n - 4) + ((v >> (n - 1)) & 1)) as u8, n - 1)
}

/// `(base, extra_bits)` of a code; the value is `base + extra`.
#[inline]
fn unbucket(code: u32) -> (u32, u32) {
    if code < 16 {
        return (code, 0);
    }
    let c = code - 16;
    let n = c / 2 + 4;
    ((2 | (c & 1)) << (n - 1), n - 1)
}

/// Largest code `bucket` produces (for `u32::MAX`).
const MAX_CODE: u32 = 16 + 2 * (31 - 4) + 1;

// ----------------------------------------------------------------------------------------
// Huffman tables
// ----------------------------------------------------------------------------------------

/// Code lengths limited to `MAX_BITS`. Lengthens the rarest short codes until the Kraft
/// sum fits; deterministic (ties go to the lowest symbol).
fn code_lengths(freqs: &[u32; 256]) -> [u8; 256] {
    let used = freqs.iter().filter(|&&f| f > 0).count();
    let mut out = [0u8; 256];
    if used <= 1 {
        if let Some(s) = freqs.iter().position(|&f| f > 0) {
            out[s] = 1;
        }
        return out;
    }
    let raw = crate::entropy::huffman::raw_code_lengths(freqs);
    let mut kraft = 0u32;
    for s in 0..256 {
        if freqs[s] > 0 {
            out[s] = raw[s].clamp(1, MAX_BITS) as u8;
            kraft += 1 << (MAX_BITS - out[s] as u32);
        }
    }
    while kraft > TABLE as u32 {
        let mut pick = usize::MAX;
        for s in 0..256 {
            if out[s] == 0 || out[s] as u32 >= MAX_BITS {
                continue;
            }
            if pick == usize::MAX
                || out[s] > out[pick]
                || (out[s] == out[pick] && freqs[s] < freqs[pick])
            {
                pick = s;
            }
        }
        out[pick] += 1;
        kraft -= 1 << (MAX_BITS - out[pick] as u32);
    }
    out
}

/// LSB-first canonical codes: `(bit-reversed code, len)` per symbol.
fn canonical(lens: &[u8; 256]) -> [(u32, u32); 256] {
    let mut count = [0u32; MAX_BITS as usize + 1];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; MAX_BITS as usize + 1];
    let mut code = 0u32;
    for l in 1..=MAX_BITS as usize {
        code = (code + count[l - 1]) << 1;
        next[l] = code;
    }
    let mut out = [(0u32, 0u32); 256];
    for s in 0..256 {
        let l = lens[s] as u32;
        if l > 0 {
            out[s] = (next[l as usize].reverse_bits() >> (32 - l), l);
            next[l as usize] += 1;
        }
    }
    out
}

fn write_table(lens: &[u8; 256], out: &mut Vec<u8>) {
    let last = lens.iter().rposition(|&l| l > 0).unwrap_or(0);
    out.push(last as u8);
    for pair in lens[..=last].chunks(2) {
        out.push(pair[0] | (pair.get(1).copied().unwrap_or(0) << 4));
    }
}

/// Decode table: `(symbol << 4) | len`; `0` marks a bit pattern no code uses.
struct Table(Box<[u16; TABLE]>);

impl Table {
    fn read(p: &mut &[u8]) -> Result<Table> {
        let bad = || Error::CorruptStream("fast-decode: bad Huffman table".into());
        let (&last, rest) = p.split_first().ok_or_else(bad)?;
        let n = last as usize + 1;
        let packed = rest.get(..n.div_ceil(2)).ok_or_else(bad)?;
        *p = &rest[n.div_ceil(2)..];
        let mut lens = [0u8; 256];
        for s in 0..n {
            lens[s] = (packed[s / 2] >> (4 * (s % 2))) & 15;
        }
        let mut kraft = 0u32;
        for &l in &lens {
            if l as u32 > MAX_BITS {
                return Err(bad());
            }
            if l > 0 {
                kraft += 1 << (MAX_BITS - l as u32);
            }
        }
        // Over-full codes would overlap in the table; empty ones code nothing.
        if kraft == 0 || kraft > TABLE as u32 {
            return Err(bad());
        }
        let codes = canonical(&lens);
        let mut t = Box::new([0u16; TABLE]);
        for s in 0..256 {
            let (code, len) = codes[s];
            if len == 0 {
                continue;
            }
            let mut i = code as usize;
            while i < TABLE {
                t[i] = ((s as u16) << 4) | len as u16;
                i += 1 << len;
            }
        }
        Ok(Table(t))
    }
}

// ----------------------------------------------------------------------------------------
// bit reader
// ----------------------------------------------------------------------------------------

/// LSB-first reader. After `refill` at least 56 bits are buffered; past the end of the
/// data it reads zeros, and `check_end` turns any over-read into an error.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut b = Bits {
            data,
            pos: 0,
            buf: 0,
            n: 0,
        };
        b.refill();
        b
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.pos + 8 <= self.data.len() {
            // SAFETY: the bound above keeps the 8-byte read inside `data`.
            let w = unsafe { (self.data.as_ptr().add(self.pos) as *const u64).read_unaligned() };
            self.buf |= u64::from_le(w) << self.n;
            self.pos += ((63 - self.n) >> 3) as usize;
            self.n |= 56;
        } else {
            while self.n <= 56 {
                let b = self.data.get(self.pos).copied().unwrap_or(0);
                self.buf |= (b as u64) << self.n;
                self.pos += 1;
                self.n += 8;
            }
        }
    }

    /// One symbol. A pattern no code uses has length 0: nothing is consumed and `bad`
    /// latches, so the hot loop needs no branch.
    #[inline(always)]
    fn sym(&mut self, t: &Table, bad: &mut bool) -> u32 {
        let e = t.0[(self.buf as usize) & (TABLE - 1)];
        let len = (e & 15) as u32;
        *bad |= len == 0;
        self.buf >>= len;
        self.n -= len;
        (e >> 4) as u32
    }

    /// `k <= 32` raw bits; needs `k <= n` (call `refill` first).
    #[inline(always)]
    fn take(&mut self, k: u32) -> u32 {
        let v = (self.buf & ((1u64 << k) - 1)) as u32;
        self.buf >>= k;
        self.n -= k;
        v
    }

    fn check_end(&self) -> Result<()> {
        let consumed = (self.pos as u64) * 8 - self.n as u64;
        if consumed > (self.data.len() as u64) * 8 {
            return Err(Error::CorruptStream(
                "fast-decode: bit stream overrun".into(),
            ));
        }
        Ok(())
    }
}

// ----------------------------------------------------------------------------------------
// encode
// ----------------------------------------------------------------------------------------

struct Block {
    lits: Vec<u8>,
    /// `(literal run, match length, distance)`.
    seqs: Vec<(u32, u32, u32)>,
}

/// Turn the parser's sequences (LZMA-style repeat semantics) into blocks of plain
/// `(literal run, length, distance)` triples over `buf[start..]`.
fn blocks_of(seqs: &[Seq], buf: &[u8], start: usize) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut cur = Block {
        lits: Vec::new(),
        seqs: Vec::new(),
    };
    let mut reps = Reps::new();
    let mut run = 0u32;
    let mut pos = start;
    let mut block_start = start;
    for s in seqs {
        let (len, dist) = match *s {
            Seq::Lit(b) => {
                cur.lits.push(b);
                run += 1;
                pos += 1;
                continue;
            }
            Seq::New(len, off) => {
                reps.update(off);
                (len, off)
            }
            Seq::Rep0(len) | Seq::Rep0Short(len) => (len, reps.v[0]),
            Seq::Rep(k, len) => {
                reps.move_to_front(k as usize);
                (len, reps.v[0])
            }
            Seq::Ldm(len, off) => (len, off),
        };
        cur.seqs.push((run, len, dist));
        run = 0;
        pos += len as usize;
        if pos - block_start >= BLOCK_OUT {
            blocks.push(std::mem::replace(
                &mut cur,
                Block {
                    lits: Vec::new(),
                    seqs: Vec::new(),
                },
            ));
            block_start = pos;
        }
    }
    debug_assert_eq!(pos, buf.len());
    if !cur.lits.is_empty() || !cur.seqs.is_empty() || blocks.is_empty() {
        blocks.push(cur);
    }
    blocks
}

/// Group the 256 previous-literal contexts into at most `k` clusters (k-means on code
/// cost). Returns the context map and the number of non-empty clusters.
fn cluster(hist: &[[u32; 256]], k: usize) -> ([u8; 256], usize) {
    let mut map = [0u8; 256];
    let mut active: Vec<usize> = (0..256)
        .filter(|&c| hist[c].iter().any(|&x| x > 0))
        .collect();
    if k <= 1 || active.len() <= 1 {
        return (map, 1);
    }
    let totals: Vec<u64> = hist
        .iter()
        .map(|h| h.iter().map(|&x| x as u64).sum())
        .collect();
    active.sort_by(|&a, &b| totals[b].cmp(&totals[a]).then(a.cmp(&b)));
    let k = k.min(active.len());
    for (i, &c) in active.iter().enumerate() {
        map[c] = if i < k { i as u8 } else { 0 };
    }
    // Sparse view of each context: (symbol, count).
    let sparse: Vec<Vec<(usize, f64)>> = (0..256)
        .map(|c| {
            (0..256)
                .filter(|&s| hist[c][s] > 0)
                .map(|s| (s, hist[c][s] as f64))
                .collect()
        })
        .collect();
    for round in 0..6 {
        let mut sum = vec![[0f64; 256]; k];
        for &c in &active {
            for &(s, x) in &sparse[c] {
                sum[map[c] as usize][s] += x;
            }
        }
        let cost: Vec<[f64; 256]> = sum
            .iter()
            .map(|h| {
                let n: f64 = h.iter().sum::<f64>() + 25.6;
                let mut c = [0f64; 256];
                for s in 0..256 {
                    c[s] = -((h[s] + 0.1) / n).log2();
                }
                c
            })
            .collect();
        let mut moved = false;
        for &c in &active {
            let mut best = (f64::MAX, 0usize);
            for (j, cj) in cost.iter().enumerate() {
                let bits: f64 = sparse[c].iter().map(|&(s, x)| x * cj[s]).sum();
                if bits < best.0 {
                    best = (bits, j);
                }
            }
            if map[c] as usize != best.1 {
                map[c] = best.1 as u8;
                moved = true;
            }
        }
        if !moved && round > 0 {
            break;
        }
    }
    // Drop empty clusters so every transmitted table codes something.
    let mut renum = [u8::MAX; 16];
    let mut used = 0usize;
    for &c in &active {
        let j = map[c] as usize;
        if renum[j] == u8::MAX {
            renum[j] = used as u8;
            used += 1;
        }
    }
    for c in 0..256 {
        map[c] = if hist[c].iter().any(|&x| x > 0) {
            renum[map[c] as usize]
        } else {
            0
        };
    }
    (map, used)
}

/// The context a literal is coded under: the previous literal of its own stream.
#[inline]
fn lit_ctx(lits: &[u8], q: usize, i: usize) -> usize {
    if i.is_multiple_of(q) {
        0
    } else {
        lits[i - 1] as usize
    }
}

fn huff_literals(lits: &[u8], q: usize, map: &[u8; 256], k: usize) -> Vec<u8> {
    let mut freqs = vec![[0u32; 256]; k];
    for i in 0..lits.len() {
        freqs[map[lit_ctx(lits, q, i)] as usize][lits[i] as usize] += 1;
    }
    let mut out = vec![LIT_HUFF, k as u8];
    if k > 1 {
        for pair in map.chunks(2) {
            out.push(pair[0] | (pair[1] << 4));
        }
    }
    let codes: Vec<[(u32, u32); 256]> = freqs
        .iter()
        .map(|f| {
            let lens = code_lengths(f);
            write_table(&lens, &mut out);
            canonical(&lens)
        })
        .collect();
    let streams: Vec<Vec<u8>> = (0..lits.len())
        .step_by(q)
        .map(|s0| {
            let mut w = BitWriter::new();
            for i in s0..(s0 + q).min(lits.len()) {
                let (c, l) = codes[map[lit_ctx(lits, q, i)] as usize][lits[i] as usize];
                w.put(c, l);
            }
            w.finish()
        })
        .collect();
    for k in 0..4 {
        put_varint(&mut out, streams.get(k).map_or(0, |s| s.len()) as u64);
    }
    for s in &streams {
        out.extend_from_slice(s);
    }
    out
}

fn encode_literals(lits: &[u8], out: &mut Vec<u8>) {
    if lits.is_empty() {
        out.push(LIT_RAW);
        return;
    }
    if lits.iter().all(|&b| b == lits[0]) {
        out.push(LIT_RLE);
        out.push(lits[0]);
        return;
    }
    let q = lits.len().div_ceil(4);
    let mut hist = vec![[0u32; 256]; 256];
    for i in 0..lits.len() {
        hist[lit_ctx(lits, q, i)][lits[i] as usize] += 1;
    }
    // Cluster counts are tried, not guessed: tables cost bytes, so small blocks keep 1.
    let mut best: Option<Vec<u8>> = None;
    for k in [1usize, 2, 4, 8, 16] {
        if k > 1 && lits.len() < k * 512 {
            break;
        }
        let (map, used) = cluster(&hist, k);
        let enc = huff_literals(lits, q, &map, used);
        if best.as_ref().is_none_or(|b| enc.len() < b.len()) {
            best = Some(enc);
        }
    }
    let huff = best.expect("k = 1 always runs");
    if huff.len() < lits.len() + 1 {
        out.extend_from_slice(&huff);
    } else {
        out.push(LIT_RAW);
        out.extend_from_slice(lits);
    }
}

fn encode_seqs(seqs: &[(u32, u32, u32)], reps: &mut [u32; 4], out: &mut Vec<u8>) {
    // Resolve distances to repeat codes first; Huffman needs the histograms up front.
    let mut syms = Vec::with_capacity(seqs.len());
    let mut freqs = [[0u32; 256]; 3];
    for &(ll, ml, dist) in seqs {
        let ofv = match reps.iter().position(|&r| r == dist) {
            Some(k) => {
                reps[..=k].rotate_right(1);
                k as u32
            }
            None => {
                reps.rotate_right(1);
                reps[0] = dist;
                dist + 3
            }
        };
        let v = [ll, ml - 1, ofv];
        for (f, &x) in freqs.iter_mut().zip(&v) {
            f[bucket(x).0 as usize] += 1;
        }
        syms.push(v);
    }
    let codes: Vec<[(u32, u32); 256]> = freqs
        .iter()
        .map(|f| {
            let lens = code_lengths(f);
            write_table(&lens, out);
            canonical(&lens)
        })
        .collect();
    let mut w = BitWriter::new();
    for v in &syms {
        let b = v.map(bucket);
        for k in 0..3 {
            let (c, l) = codes[k][b[k].0 as usize];
            w.put(c, l);
        }
        for k in 0..3 {
            let (base, nb) = unbucket(b[k].0 as u32);
            w.put(v[k] - base, nb);
        }
    }
    let bits = w.finish();
    put_varint(out, bits.len() as u64);
    out.extend_from_slice(&bits);
}

/// Encode the sequences covering `buf[start..]`.
pub(super) fn encode(seqs: &[Seq], buf: &[u8], start: usize) -> Vec<u8> {
    let blocks = blocks_of(seqs, buf, start);
    let mut out = Vec::with_capacity((buf.len() - start) / 2);
    put_varint(&mut out, blocks.len() as u64);
    let mut reps = REPS0;
    for b in &blocks {
        put_varint(&mut out, b.lits.len() as u64);
        put_varint(&mut out, b.seqs.len() as u64);
        encode_literals(&b.lits, &mut out);
        if !b.seqs.is_empty() {
            encode_seqs(&b.seqs, &mut reps, &mut out);
        }
    }
    out
}

// ----------------------------------------------------------------------------------------
// decode
// ----------------------------------------------------------------------------------------

fn corrupt(what: &str) -> Error {
    Error::CorruptStream(format!("fast-decode: {what}"))
}

fn take_bytes<'a>(p: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    if n > p.len() {
        return Err(corrupt("truncated block"));
    }
    let (a, b) = p.split_at(n);
    *p = b;
    Ok(a)
}

fn decode_literals(p: &mut &[u8], n: usize, lits: &mut Vec<u8>) -> Result<()> {
    lits.clear();
    let (&kind, rest) = p.split_first().ok_or_else(|| corrupt("truncated block"))?;
    *p = rest;
    match kind {
        LIT_RAW => lits.extend_from_slice(take_bytes(p, n)?),
        LIT_RLE => {
            let b = take_bytes(p, 1)?[0];
            lits.resize(n, b);
        }
        LIT_HUFF => {
            let (&k, rest) = p.split_first().ok_or_else(|| corrupt("truncated block"))?;
            *p = rest;
            let k = k as usize;
            if !(1..=16).contains(&k) {
                return Err(corrupt("bad literal cluster count"));
            }
            let mut map = [0u8; 256];
            if k > 1 {
                let packed = take_bytes(p, 128)?;
                for c in 0..256 {
                    map[c] = (packed[c / 2] >> (4 * (c % 2))) & 15;
                    if map[c] as usize >= k {
                        return Err(corrupt("literal context map names a missing table"));
                    }
                }
            }
            let tabs: Vec<Table> = (0..k).map(|_| Table::read(p)).collect::<Result<_>>()?;
            let mut s = [&p[..0]; 4];
            let mut len = [0usize; 4];
            for l in len.iter_mut() {
                *l = get_varint(p)? as usize;
            }
            for k in 0..4 {
                s[k] = take_bytes(p, len[k])?;
            }
            let q = n.div_ceil(4);
            let segs = [
                q.min(n),
                q.min(n.saturating_sub(q)),
                q.min(n.saturating_sub(2 * q)),
                n.saturating_sub(3 * q),
            ];
            lits.resize(n, 0);
            let (o0, rest) = lits.split_at_mut(segs[0]);
            let (o1, rest) = rest.split_at_mut(segs[1]);
            let (o2, o3) = rest.split_at_mut(segs[2]);
            let mut r = s.map(Bits::new);
            let mut bad = false;
            let mut prev = [0usize; 4];
            // Four independent streams, five symbols each per refill. Each stream's
            // context is its own previous literal, so the chains stay independent.
            let common = segs[3];
            let mut i = 0;
            macro_rules! lit {
                ($j:expr) => {{
                    let b = r[$j].sym(&tabs[map[prev[$j]] as usize], &mut bad);
                    prev[$j] = b as usize;
                    b as u8
                }};
            }
            while i + 5 <= common {
                for rr in r.iter_mut() {
                    rr.refill();
                }
                for x in i..i + 5 {
                    o0[x] = lit!(0);
                    o1[x] = lit!(1);
                    o2[x] = lit!(2);
                    o3[x] = lit!(3);
                }
                i += 5;
            }
            for (j, o) in [o0, o1, o2, o3].into_iter().enumerate() {
                for byte in o.iter_mut().skip(i) {
                    r[j].refill();
                    *byte = lit!(j);
                }
            }
            if bad {
                return Err(corrupt("invalid literal code"));
            }
            for rr in &r {
                rr.check_end()?;
            }
        }
        _ => return Err(corrupt("unknown literal mode")),
    }
    Ok(())
}

/// Decode a fast-decode body, appending to `out` (which may already hold a dictionary
/// prefix that distances can reach into). Stops with an error rather than write past
/// `max_len` total bytes.
pub(super) fn decode(mut p: &[u8], out: &mut Vec<u8>, max_len: usize) -> Result<()> {
    let n_blocks = get_varint(&mut p)? as usize;
    if n_blocks > max_len + 1 {
        return Err(corrupt("block count exceeds the output size"));
    }
    out.reserve(max_len.saturating_sub(out.len()));
    let mut reps = REPS0;
    let mut lits = Vec::new();
    for _ in 0..n_blocks {
        let n_lits = get_varint(&mut p)? as usize;
        let n_seq = get_varint(&mut p)? as usize;
        let room = max_len - out.len();
        if n_lits > room || n_seq > room {
            return Err(corrupt("block larger than the chunk"));
        }
        decode_literals(&mut p, n_lits, &mut lits)?;
        let mut lit_at = 0usize;
        if n_seq > 0 {
            let tables = [
                Table::read(&mut p)?,
                Table::read(&mut p)?,
                Table::read(&mut p)?,
            ];
            let len = get_varint(&mut p)? as usize;
            let mut r = Bits::new(take_bytes(&mut p, len)?);
            let mut bad = false;
            for _ in 0..n_seq {
                r.refill();
                let c = [
                    r.sym(&tables[0], &mut bad),
                    r.sym(&tables[1], &mut bad),
                    r.sym(&tables[2], &mut bad),
                ];
                let mut v = [0u32; 3];
                for k in 0..3 {
                    if c[k] > MAX_CODE {
                        bad = true;
                        continue;
                    }
                    let (base, nb) = unbucket(c[k]);
                    r.refill();
                    v[k] = base.wrapping_add(r.take(nb));
                }
                if bad {
                    return Err(corrupt("invalid sequence code"));
                }
                let (ll, ml) = (v[0] as usize, v[1] as usize + 1);
                if v[2] < 4 {
                    reps[..=v[2] as usize].rotate_right(1);
                } else {
                    reps.rotate_right(1);
                    reps[0] = v[2] - 3;
                }
                let dist = reps[0] as usize;
                let run = lits
                    .get(lit_at..lit_at.wrapping_add(ll))
                    .ok_or_else(|| corrupt("literal run past the block's literals"))?;
                // Saturating: on 32-bit targets (WASM) the sum of two hostile u32s wraps.
                if out.len().saturating_add(ll).saturating_add(ml) > max_len {
                    return Err(corrupt("sequence writes past the chunk"));
                }
                out.extend_from_slice(run);
                lit_at += ll;
                if dist == 0 || dist > out.len() {
                    return Err(corrupt("distance reaches before the chunk"));
                }
                super::copy_match(out, dist, ml as u32);
            }
            r.check_end()?;
        }
        if out.len().saturating_add(n_lits - lit_at) > max_len {
            return Err(corrupt("literals write past the chunk"));
        }
        out.extend_from_slice(&lits[lit_at..]);
    }
    if !p.is_empty() {
        return Err(corrupt("trailing bytes after the last block"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_round_trips_every_width() {
        for v in (0..5000u32).chain([u32::MAX, u32::MAX - 1, 1 << 31, (1 << 20) + 7]) {
            let (c, nb) = bucket(v);
            let (base, nb2) = unbucket(c as u32);
            assert_eq!(nb, nb2, "{v}");
            assert!(v >= base && (v - base) < (1u64 << nb) as u32 || nb == 0 && v == base);
            assert!(c as u32 <= MAX_CODE);
        }
    }

    #[test]
    fn lengths_fit_the_table_for_skewed_histograms() {
        let mut f = [0u32; 256];
        for (i, x) in f.iter_mut().enumerate() {
            *x = 1 << (i % 31);
        }
        let lens = code_lengths(&f);
        let kraft: u32 = lens
            .iter()
            .filter(|&&l| l > 0)
            .map(|&l| 1 << (MAX_BITS - l as u32))
            .sum();
        assert!(kraft <= TABLE as u32);
        assert!(lens.iter().all(|&l| l as u32 <= MAX_BITS && l > 0));
    }
}
