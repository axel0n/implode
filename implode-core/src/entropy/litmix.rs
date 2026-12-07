use super::rc::{RangeDecoder, RangeEncoder};

const PB: u32 = 12;
const PT: u32 = 1 << PB;
const N_CAP: u16 = 14;
const INIT: u16 = ((PT / 2) << 4) as u16;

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

fn upd_calc(s: u16, bit: u32) -> u16 {
    let (q, n) = ((s >> 4) as i32, s & 15);
    let target = ((bit ^ 1) << PB) as i32;
    let q2 = (q + (((target - q) * RATE[n as usize]) >> 16)).clamp(1, PT as i32 - 1);
    ((q2 as u16) << 4) | (n + 1).min(N_CAP)
}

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

pub const SPARSE_CTXS: usize = 1 << 12;

#[inline(always)]
pub fn sparse_ctx(kind: u8, hist: &[u8], prev_was_lit: bool) -> usize {
    let n = hist.len();
    let at = |d: usize| if n >= d { hist[n - d] as usize } else { 0 };
    let far = if kind == 1 { at(3) } else { at(4) };
    let _ = prev_was_lit;
    (at(2) << 4) | (far >> 4)
}

#[inline(always)]
fn row(t: &mut Trees, k: usize, c: usize) -> &mut [u16; 0x100] {
    (&mut t.t[k][c << 8..][..0x100]).try_into().unwrap()
}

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

#[derive(Debug, Clone)]
// this feature made me hate my life
pub struct CountLit3 {
    m: [Trees; 3],
}

impl CountLit3 {
    pub fn new(c1: usize, c2: usize, c3: usize) -> CountLit3 {
        CountLit3 {
            m: [Trees::new(c1), Trees::new(c2), Trees::new(c3)],
        }
    }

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

    pub fn encode(&mut self, rc: &mut RangeEncoder, c: [usize; 3], byte: u8, matched: Option<u8>) {
        self.code(c, byte, matched, |p, bit| {
            rc.encode_bit_p(p, PB, bit);
            bit
        });
    }

    #[inline(always)]
    pub fn decode(&mut self, rc: &mut RangeDecoder, c: [usize; 3], matched: Option<u8>) -> u8 {
        let u: &[u16; 2 << 16] = &UPD;
        let [a, b, cc] = &mut self.m;
        let mut sym = 1usize;
        let mut p;
        if let Some(mb) = matched {
            let mut r = [&mut *a, &mut *b, &mut *cc]
                .into_iter()
                .zip(c)
                .map(|(t, c)| {
                    let [x, y, z] = &mut t.t;
                    [x, y, z].map(|v| -> &mut [u16; 0x100] {
                        (&mut v[c << 8..][..0x100]).try_into().unwrap()
                    })
                });
            let mut r: [[&mut [u16; 0x100]; 3]; 3] =
                [r.next().unwrap(), r.next().unwrap(), r.next().unwrap()];
            let avg = |r: &[[&mut [u16; 0x100]; 3]; 3], t: usize, i: usize| {
                ((r[0][t][i] >> 4) as u32 + (r[1][t][i] >> 4) as u32 + (r[2][t][i] >> 4) as u32) / 3
            };
            let mb = mb as usize;
            let mut level = 7;
            let mut mbit = (mb >> 7) & 1;
            p = avg(&r, 1 + mbit, 1);
            loop {
                let next_mbit = (mb >> (level.max(1) - 1)) & 1;
                let child = (sym << 1) | mbit;
                let (pm, px) = if level > 0 {
                    (avg(&r, 1 + next_mbit, child), avg(&r, 0, child ^ 1))
                } else {
                    (0, 0)
                };
                let bit = rc.decode_bit_p(p, PB);
                for m in r.iter_mut() {
                    m[1 + mbit][sym] = upd(u, m[1 + mbit][sym], bit);
                }
                sym = (sym << 1) | bit as usize;
                if level == 0 {
                    return (sym & 0xFF) as u8;
                }
                level -= 1;
                if bit as usize != mbit {
                    p = px;
                    break;
                }
                p = pm;
                mbit = next_mbit;
            }
        } else {
            let (t1, t2, t3) = (row(a, 0, c[0]), row(b, 0, c[1]), row(cc, 0, c[2]));
            p = ((t1[1] >> 4) as u32 + (t2[1] >> 4) as u32 + (t3[1] >> 4) as u32) / 3;
        }
        let t1 = row(a, 0, c[0]);
        let t2 = row(b, 0, c[1]);
        let t3 = row(cc, 0, c[2]);
        let avg = |t1: &[u16; 0x100], t2: &[u16; 0x100], t3: &[u16; 0x100], i: usize| {
            ((t1[i] >> 4) as u32 + (t2[i] >> 4) as u32 + (t3[i] >> 4) as u32) / 3
        };
        while sym < 0x100 {
            let (p0, p1) = if sym < 0x80 {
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
