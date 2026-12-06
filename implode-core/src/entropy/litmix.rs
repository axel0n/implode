//! Count-adaptive three-context literal model (chunk v25, lab idea 8).
//!
//! Same three bit-tree context models and plain average as `MixedLitModel3` (class /
//! exact order-1 / order-2, with matched-literal nodes), but every node is a 16-bit state
//! `p12 << 4 | n`: a 12-bit P(bit = 0) plus a hit count. The update moves `p` by
//! `1 / (n + 1.5)`, floored at the production rate 1/16, so a fresh context learns from its
//! first few bits instead of creeping from 1/2. Tables use the `SplitLitModel3` layout and
//! the plain-literal decode speculates both children, so decode cost stays near mix3.

use super::rc::{RangeDecoder, RangeEncoder};

/// Probability precision of this model.
const PB: u32 = 12;
const PT: u32 = 1 << PB;
/// Hit-count cap: from here on the rate is the floor.
const N_CAP: u16 = 14;
const INIT: u16 = ((PT / 2) << 4) as u16;

/// `RATE[n]` = 65536 / (n + 1.5), floored at 1/16 (16.16).
const RATE: [i32; 16] = {
    let mut t = [0i32; 16];
    let mut n = 0;
    while n < 16 {
        let r = 131072 / (2 * n as i32 + 3);
        t[n] = if r > 4096 { r } else { 4096 };
        n += 1;
    }
    t
};

/// Post-bit state of `s` (12-bit P(0) << 4 | hit count).
fn upd_calc(s: u16, bit: u32) -> u16 {
    let (q, n) = ((s >> 4) as i32, s & 15);
    let target = ((bit ^ 1) << PB) as i32;
    let q2 = (q + (((target - q) * RATE[n as usize]) >> 16)).clamp(1, PT as i32 - 1);
    ((q2 as u16) << 4) | (n + 1).min(N_CAP)
}

/// `UPD[bit << 16 | state]`: the update as one lookup, built once.
static UPD: std::sync::LazyLock<Box<[u16; 2 << 16]>> = std::sync::LazyLock::new(|| {
    let mut t: Box<[u16; 2 << 16]> = vec![0u16; 2 << 16].try_into().unwrap();
    for s in 0..(1u32 << 16) {
        for bit in 0..2 {
            t[((bit << 16) | s) as usize] = upd_calc(s as u16, bit);
        }
    }
    t
});

#[inline(always)]
fn upd(t: &[u16; 2 << 16], s: u16, bit: u32) -> u16 {
    t[((bit as usize) << 16) | s as usize]
}

/// Context count of [`sparse_ctx`].
pub const SPARSE_CTXS: usize = 1 << 12;

/// Sparse first context (lab idea 7), skipping the order-1 byte the other two models
/// use: kind 1 = (byte at distance 2, top nibble at distance 3), kind 2 = (distance 2,
/// top nibble at distance 4); plus the previous-token-was-literal flag. `hist` is
/// everything before the literal.
#[inline(always)]
pub fn sparse_ctx(kind: u8, hist: &[u8], prev_was_lit: bool) -> usize {
    let n = hist.len();
    let at = |d: usize| if n >= d { hist[n - d] as usize } else { 0 };
    let far = if kind == 1 { at(3) } else { at(4) };
    let _ = prev_was_lit; // shortcut: flag dropped to halve the table (decode cache), re-add if a wider table pays
    (at(2) << 4) | (far >> 4)
}

/// One context model: plain / matched-bit-0 / matched-bit-1 trees, each `ctxs * 0x100`
/// (the `SplitLitModel3` layout: ordinary literals touch only `plain`).
#[derive(Debug, Clone)]
struct Trees {
    t: [Vec<u16>; 3],
}

impl Trees {
    fn new(ctxs: usize) -> Trees {
        Trees {
            t: [0; 3].map(|_| vec![INIT; ctxs * 0x100]),
        }
    }
}

/// The count-adaptive 3-mix model (encoder and decoder).
#[derive(Debug, Clone)]
pub struct CountLit3 {
    m: [Trees; 3],
}

impl CountLit3 {
    /// Context counts for the three models (as `MixedLitModel3`).
    pub fn new(c1: usize, c2: usize, c3: usize) -> CountLit3 {
        CountLit3 {
            m: [Trees::new(c1), Trees::new(c2), Trees::new(c3)],
        }
    }

    /// One literal; `bitfn(p, enc_bit)` codes a bit under `p` = P(0) in 1/4096 and returns
    /// it (the encoder passes the byte's bit, the decoder ignores it). Shared walk, so the
    /// encoder and the matched-literal decoder cannot drift apart.
    #[inline(always)]
    fn code(
        &mut self,
        c: [usize; 3],
        byte: u8,
        matched: Option<u8>,
        mut bitfn: impl FnMut(u32, u32) -> u32,
    ) -> u8 {
        let o = [c[0] << 8, c[1] << 8, c[2] << 8];
        let m = &mut self.m;
        let u: &[u16; 2 << 16] = &UPD;
        let mut step = |tree: usize, i: usize, ebit: u32| -> u32 {
            let p = (0..3)
                .map(|k| (m[k].t[tree][o[k] + i] >> 4) as u32)
                .sum::<u32>()
                / 3;
            let bit = bitfn(p, ebit);
            for k in 0..3 {
                let s = &mut m[k].t[tree][o[k] + i];
                *s = upd(u, *s, bit);
            }
            bit
        };
        let mut symbol = 1usize;
        let mut b = byte;
        if let Some(mut mb) = matched {
            loop {
                let match_bit = (mb >> 7) as usize;
                mb <<= 1;
                let bit = step(1 + match_bit, symbol, (b >> 7) as u32);
                b <<= 1;
                symbol = (symbol << 1) | bit as usize;
                if match_bit as u32 != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = step(0, symbol, (b >> 7) as u32);
            b <<= 1;
            symbol = (symbol << 1) | bit as usize;
        }
        (symbol & 0xFF) as u8
    }

    /// Encode `byte` under the three contexts.
    pub fn encode(&mut self, rc: &mut RangeEncoder, c: [usize; 3], byte: u8, matched: Option<u8>) {
        self.code(c, byte, matched, |p, bit| {
            rc.encode_bit_p(p, PB, bit);
            bit
        });
    }

    /// Decode one byte under the three contexts.
    #[inline(always)]
    pub fn decode(&mut self, rc: &mut RangeDecoder, c: [usize; 3], matched: Option<u8>) -> u8 {
        if matched.is_some() {
            return self.code(c, 0, matched, |p, _| rc.decode_bit_p(p, PB));
        }
        // Plain literal: both children's averages load while the current bit decodes
        // (children are never the node being updated), as in `SplitLitModel3`.
        let u: &[u16; 2 << 16] = &UPD;
        let [a, b, cc] = &mut self.m;
        let t1: &mut [u16; 0x100] = (&mut a.t[0][c[0] << 8..][..0x100]).try_into().unwrap();
        let t2: &mut [u16; 0x100] = (&mut b.t[0][c[1] << 8..][..0x100]).try_into().unwrap();
        let t3: &mut [u16; 0x100] = (&mut cc.t[0][c[2] << 8..][..0x100]).try_into().unwrap();
        let avg = |t1: &[u16; 0x100], t2: &[u16; 0x100], t3: &[u16; 0x100], i: usize| {
            ((t1[i] >> 4) as u32 + (t2[i] >> 4) as u32 + (t3[i] >> 4) as u32) / 3
        };
        let mut sym = 1usize;
        let mut p = avg(t1, t2, t3, 1);
        for level in 0..8 {
            let (p0, p1) = if level < 7 {
                (avg(t1, t2, t3, sym << 1), avg(t1, t2, t3, (sym << 1) | 1))
            } else {
                (0, 0)
            };
            let bit = rc.decode_bit_p(p, PB);
            t1[sym] = upd(u, t1[sym], bit);
            t2[sym] = upd(u, t2[sym], bit);
            t3[sym] = upd(u, t3[sym], bit);
            sym = (sym << 1) | bit as usize;
            p = if bit != 0 { p1 } else { p0 };
        }
        (sym & 0xFF) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_lit3_round_trips() {
        let mut data = Vec::new();
        for i in 0..20000u32 {
            data.push(b"the quick brown fox jumps over the lazy dog "[(i % 44) as usize]);
            if i.is_multiple_of(97) {
                data.push((i.wrapping_mul(7919) >> 3) as u8);
            }
        }
        let ctx = |i: usize, d: &[u8]| {
            let b1 = if i > 0 { d[i - 1] } else { 0 } as usize;
            let b2 = if i > 1 { d[i - 2] } else { 0 } as usize;
            [b1 >> 4, b1 << 1, (b1 << 4) | (b2 >> 4)]
        };
        let pred = |i: usize, d: &[u8]| (i.is_multiple_of(5) && i >= 44).then(|| d[i - 44]);
        let mut m = CountLit3::new(16, 512, 4096);
        let mut rc = RangeEncoder::new();
        for i in 0..data.len() {
            m.encode(&mut rc, ctx(i, &data), data[i], pred(i, &data));
        }
        let bytes = rc.finish();
        assert!(bytes.len() < data.len() / 4);
        let mut m = CountLit3::new(16, 512, 4096);
        let mut rd = RangeDecoder::new(&bytes);
        let mut out = Vec::new();
        for i in 0..data.len() {
            let (c, p) = (ctx(i, &out), pred(i, &out));
            let b = m.decode(&mut rd, c, p);
            out.push(b);
        }
        assert_eq!(out, data);
    }
}
