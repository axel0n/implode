mod fastlz;

use crate::dict::Dictionary;
use crate::entropy::huffman::{deserialize_tables, serialize_tables, HuffmanBitReader};
use crate::entropy::{
    Backend, BitReader, BitWriter, HuffmanCodec, Model, RansDecoder, RansEncoder, MAX_MATCH_LEN,
};
use crate::filters::{read_filter_header, write_filter_header, Filter};
use crate::lz::ldm::{Ldm, LdmConfig};
use crate::lz::{Match, MatchConfig, MatchFinder, MatchFinderBase, MultiHashMatchFinder, Parse};
use crate::{Error, Mode, Result};
use rayon::prelude::*;

pub mod flags {
    pub const LIT: u8 = 0;
    pub const MATCH_NEW: u8 = 1;
    pub const MATCH_REP0: u8 = 2;
    pub const MATCH_REP0_SHORT: u8 = 3;
    pub const MATCH_REP1: u8 = 4;
    pub const MATCH_REP2: u8 = 5;
    pub const MATCH_REP3: u8 = 6;
    pub const MATCH_LDM: u8 = 7;

    pub const N: usize = 8;
}

pub const REP_COUNT: usize = 4;

pub const OFF_CTX: usize = 6;

pub const OFF_CTX_ROWS: usize = OFF_CTX + 1;

const LEN_DIRECT_MAX: u32 = 66;

const LEN_DIRECT: usize = 64;

const CHUNK_VERSION: u8 = 24;
const CHUNK_VERSION_MOVE4: u8 = 22;

const CHUNK_VERSION_HUFF: u8 = 8;
const CHUNK_VERSION_MODES: u8 = 9;
const CHUNK_VERSION_ADAPT: u8 = 10;
const CHUNK_VERSION_MATCHED: u8 = 11;

const MODE_LIT_HUFF: u8 = 1 << 0;
const MODE_FLAG_ORDER1: u8 = 1 << 1;
const MODE_LIT_ADAPT: u8 = 1 << 2;
const MODE_LEN_ADAPT: u8 = 1 << 3;
const MODE_OFF_ADAPT: u8 = 1 << 4;
const MODE_LIT_ACTX: u8 = 1 << 5;
const MODE_LIT_MIX: u8 = 1 << 6;
const MODE_LIT_MIX3: u8 = 1 << 7;
const CHUNK_VERSION_MIX: u8 = 14;
const CHUNK_VERSION_MIX3: u8 = 15;

const CHUNK_VERSION_LOW: u8 = 16;
pub const CHUNK_VERSION_DEINT: u8 = 17;
const CHUNK_VERSION_ADAPT2: u8 = 12;
const CHUNK_VERSION_ACTX: u8 = 13;
const CHUNK_VERSION_LEN_CTX: u8 = 18;
const CHUNK_VERSION_LEN_CTX3: u8 = 19;
const CHUNK_VERSION_FSE: u8 = 20;
const CHUNK_VERSION_FSE_BLOCKS: u8 = 21;

const CHUNK_VERSION_EXT: u8 = 25;
const EXT_LITMIX: u8 = 1 << 2;
const EXT_SPARSE_SHIFT: u8 = 3;
const EXT_FLAG_CTX: u8 = 1 << 5;
const EXT_REC: u8 = 1 << 6;
const EXT_KNOWN: u8 = 3 | EXT_LITMIX | (3 << EXT_SPARSE_SHIFT) | EXT_FLAG_CTX | EXT_REC;
const REC_STRIDE: std::ops::RangeInclusive<usize> = 16..=4096;
const REC_CTXS: usize = 32;
thread_local! {
    pub(crate) static NO_EXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, Default)]
struct FlagHist {
    p1: u8,
    p2: u8,
    last_match: u8,
    run: u32,
}

impl FlagHist {
    const N_CTX: usize = 5 * 8 + 64;

    #[inline]
    fn ctx(&self) -> usize {
        if self.p1 == flags::LIT {
            let b = match self.run {
                0 | 1 => 0,
                2..=3 => 1,
                4..=7 => 2,
                8..=15 => 3,
                _ => 4,
            };
            b * 8 + self.last_match as usize
        } else {
            40 + self.p1 as usize * 8 + self.p2 as usize
        }
    }

    #[inline]
    fn push(&mut self, f: u8) {
        if f == flags::LIT {
            self.run += 1;
        } else {
            self.run = 0;
            self.last_match = f;
        }
        self.p2 = self.p1;
        self.p1 = f;
    }
}

struct FlagDec<'a> {
    dec: RansDecoder<'a>,
    models: Vec<Model>,
    single: Option<Model>,
    ctx: bool,
    hist: FlagHist,
    prev: usize,
    counts: [usize; flags::N],
}

impl FlagDec<'_> {
    fn run(&mut self, n: usize, out: &mut Vec<u8>) -> Result<()> {
        for _ in 0..n {
            let f = if self.ctx {
                self.dec.decode(&self.models[self.hist.ctx()])?
            } else if let Some(m) = &self.single {
                self.dec.decode(m)?
            } else {
                self.dec.decode(&self.models[self.prev])?
            };
            if f as usize >= flags::N {
                return Err(Error::CorruptStream("flag out of range".into()));
            }
            self.counts[f as usize] += 1;
            self.hist.push(f);
            self.prev = f as usize;
            out.push(f);
        }
        Ok(())
    }
}

const CHUNK_VERSION_MIN: u8 = 1;

fn chunk_move_bits() -> u32 {
    if std::env::var_os("IMPLODE_LIT_FSE").is_some()
        || std::env::var_os("IMPLODE_LIT_FSE_TRIAL").is_some()
    {
        crate::entropy::rc::MOVE_BITS
    } else {
        crate::entropy::rc::MOVE_BITS_FAST
    }
}

fn decode_move_bits(version: u8) -> u32 {
    if version >= CHUNK_VERSION_MOVE4 {
        crate::entropy::rc::MOVE_BITS_FAST
    } else {
        crate::entropy::rc::MOVE_BITS
    }
}

fn is_270_record(data: &[u8]) -> bool {
    if data.len() < 8 * 270 {
        return false;
    }
    let (mut total, mut phased) = (0usize, 0usize);
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' {
            total += 1;
            if i % 270 == 269 {
                phased += 1;
            }
        }
    }
    total > 0 && phased * 10 >= total * 9
}

// weather data. WEATHER DATA. why is this the hard part
fn record_stride(data: &[u8]) -> Option<(usize, usize)> {
    let mid = data.len() / 2;
    let win = &data[mid..data.len().min(mid + (1 << 16))];
    let mut nl = win
        .iter()
        .enumerate()
        .filter(|(_, &b)| b == b'\n')
        .map(|(i, _)| i);
    let (a, b) = (nl.next()?, nl.next()?);
    let stride = b - a;
    if !REC_STRIDE.contains(&stride) || data.len() < 16 * stride {
        return None;
    }
    let phased = |d: &[u8], ph: usize| {
        let (mut total, mut hit) = (0usize, 0usize);
        for (i, &c) in d.iter().enumerate() {
            if c == b'\n' {
                total += 1;
                hit += (i % stride == ph) as usize;
            }
        }
        total >= 8 && hit * 10 >= total * 9
    };
    let ph = (mid + a) % stride;
    (phased(win, a % stride) && phased(data, ph)).then_some((stride, (stride - 1 - ph) % stride))
}

#[inline]
fn rec_ctx(col: usize, stride: usize, q: usize) -> usize {
    ((col * 16 / stride) << 1) | (q == 0) as usize
}

fn rec_bits(stride: usize) -> u32 {
    usize::BITS - (stride - 1).leading_zeros()
}

const LEN_CTX_THRESHOLD: u32 = 16;

const DP_BLOCK: usize = 1 << 20;

pub const MAX_CHAIN_ENTRIES: usize = 1 << 23;

const LEN_BASE: [u32; 6] = [67, 83, 99, 131, 163, 195];

const LEN_SLOT_BITS: [u32; 6] = [4, 4, 5, 5, 5, 5];

const LEN_LONG_BASE: u32 = 227;

const LEN_LONG_COUNT: usize = (MAX_MATCH_LEN - LEN_LONG_BASE + 1) as usize;

const LEN_LONG_FIRST_CODE: usize = LEN_DIRECT + LEN_BASE.len();

const LEN_SLOTS: usize = LEN_BASE.len();

pub const LEN_ALPHABET: usize = LEN_DIRECT + LEN_SLOTS + LEN_LONG_COUNT;

#[inline]
pub fn len_extra_bits(code: usize) -> u32 {
    if code < LEN_DIRECT {
        0
    } else if code < LEN_LONG_FIRST_CODE {
        LEN_SLOT_BITS[(code - LEN_DIRECT).min(LEN_SLOTS - 1)]
    } else {
        0
    }
}

#[inline]
pub fn len_base(code: usize) -> u32 {
    if code < LEN_DIRECT {
        3 + code as u32
    } else if code < LEN_LONG_FIRST_CODE {
        LEN_BASE[(code - LEN_DIRECT).min(LEN_SLOTS - 1)]
    } else {
        LEN_LONG_BASE + (code - LEN_LONG_FIRST_CODE) as u32
    }
}

#[inline]
pub fn len_code(len: u32) -> usize {
    debug_assert!(
        (3..=MAX_MATCH_LEN).contains(&len),
        "length {len} out of range"
    );
    if len <= LEN_DIRECT_MAX {
        return (len - 3) as usize;
    }
    if len >= LEN_LONG_BASE {
        return LEN_LONG_FIRST_CODE + (len - LEN_LONG_BASE) as usize;
    }
    let mut j = 0;
    while j + 1 < LEN_SLOTS && len >= LEN_BASE[j + 1] {
        j += 1;
    }
    LEN_DIRECT + j
}

#[inline]
pub fn len_decode(code: usize, extra: u32) -> Result<u32> {
    len_decode_v(code, extra, true, true)
}

#[inline]
pub fn len_decode_v(code: usize, extra: u32, v3: bool, v7: bool) -> Result<u32> {
    if v7 {
        if code >= LEN_ALPHABET {
            return Err(Error::CorruptStream(
                "match length code out of range".into(),
            ));
        }
        if code >= LEN_LONG_FIRST_CODE {
            let len = LEN_LONG_BASE + (code - LEN_LONG_FIRST_CODE) as u32;
            if !(3..=MAX_MATCH_LEN).contains(&len) {
                return Err(Error::CorruptStream("match length out of range".into()));
            }
            return Ok(len);
        }
    } else if v3 {
        if code >= LEN_ALPHABET_V3 {
            return Err(Error::CorruptStream(
                "match length code out of range".into(),
            ));
        }
    } else if code >= LEN_ALPHABET_V1 {
        return Err(Error::CorruptStream(
            "match length code out of range".into(),
        ));
    }
    let eb = if v7 {
        len_extra_bits(code)
    } else if v3 {
        len_extra_bits_v3(code)
    } else {
        len_extra_bits_v1(code)
    };
    if eb > 0 && extra >= (1u32 << eb) {
        return Err(Error::CorruptStream(
            "match length extra bits out of range".into(),
        ));
    }
    let base = if v7 {
        len_base(code)
    } else if v3 {
        len_base_v3(code)
    } else {
        len_base_v1(code)
    };
    let len = base.wrapping_add(extra);
    if !(3..=MAX_MATCH_LEN).contains(&len) {
        return Err(Error::CorruptStream("match length out of range".into()));
    }
    Ok(len)
}

const LEN_ALPHABET_V1: usize = 24;

const LEN_BASE_V1: [u32; 8] = [19, 20, 22, 26, 34, 50, 82, 146];

#[inline]
fn len_extra_bits_v1(code: usize) -> u32 {
    if code < 16 {
        0
    } else {
        (code - 16) as u32
    }
}

#[inline]
fn len_base_v1(code: usize) -> u32 {
    if code < 16 {
        3 + code as u32
    } else {
        LEN_BASE_V1[(code - 16).min(LEN_BASE_V1.len() - 1)]
    }
}

const LEN_ALPHABET_V3: usize = 71;

const LEN_BASE_V3: [u32; 7] = [67, 83, 99, 131, 163, 195, 227];

const LEN_SLOT_BITS_V3: [u32; 7] = [4, 4, 5, 5, 5, 5, 6];

#[inline]
fn len_extra_bits_v3(code: usize) -> u32 {
    if code < LEN_DIRECT {
        0
    } else {
        LEN_SLOT_BITS_V3[(code - LEN_DIRECT).min(LEN_SLOT_BITS_V3.len() - 1)]
    }
}

#[inline]
fn len_base_v3(code: usize) -> u32 {
    if code < LEN_DIRECT {
        3 + code as u32
    } else {
        LEN_BASE_V3[(code - LEN_DIRECT).min(LEN_BASE_V3.len() - 1)]
    }
}

pub const OFF_ALPHABET: usize = 224;

const OFF_LOW_BITS: u32 = 4;

#[inline]
pub fn off_extra_bits(code: usize) -> u32 {
    if code < 16 {
        0
    } else {
        ((code - 16) / 8) as u32
    }
}

#[inline]
pub fn off_base(code: usize) -> u32 {
    if code < 16 {
        code as u32
    } else {
        let n = 4 + (code - 16) / 8;
        let k = n - 4;
        let r = (code - 16) % 8;
        (8 + r as u32) << k
    }
}

#[inline]
pub fn off_encode(off: u32) -> (usize, u32, u32) {
    debug_assert!(off >= 1, "distance must be 1-based");
    let low = off & ((1 << OFF_LOW_BITS) - 1);
    let hi = off >> OFF_LOW_BITS;
    if hi < 16 {
        return (hi as usize, low, 0);
    }
    let n = 32 - hi.leading_zeros();
    let k = n - 4;
    let code = 16 + (n as usize - 4) * 8 + ((hi >> k) as usize - 8);
    (code, low, hi & ((1u32 << k) - 1))
}

#[inline]
pub fn off_decode(code: usize, low: u32, extra: u32) -> Result<u32> {
    if code >= OFF_ALPHABET {
        return Err(Error::CorruptStream("offset code out of range".into()));
    }
    let eb = off_extra_bits(code);
    if eb > 0 && extra >= (1u32 << eb) {
        return Err(Error::CorruptStream(
            "offset extra bits out of range".into(),
        ));
    }
    if low >= (1 << OFF_LOW_BITS) {
        return Err(Error::CorruptStream("offset low bits out of range".into()));
    }
    let off = ((off_base(code).wrapping_add(extra)) << OFF_LOW_BITS) | low;
    if off == 0 {
        return Err(Error::CorruptStream("zero match distance".into()));
    }
    Ok(off)
}

#[inline]
pub fn off_ctx(off: u32) -> usize {
    (32 - off.leading_zeros()).min(OFF_CTX as u32) as usize
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseParams {
    pub mz: MatchConfig,
    pub ldm: LdmConfig,
    pub filter: Filter,
    pub lit_ctx_bits: u32,
    pub two_pass: bool,
    pub level: u8,
    pub threads: usize,
}

pub fn parse_params(mode: Mode, level: u8, total: usize) -> ParseParams {
    let mut mz = MatchConfig::for_mode(mode, level);
    mz.window = mz.window.min(MAX_CHAIN_ENTRIES as u32);
    let ldm = LdmConfig::for_mode(mode, level).resolve(total, level);
    let (lit_ctx_bits, two_pass) = match mode {
        Mode::Fast => (4u32, false),
        Mode::Balanced => (
            std::env::var("IMPLODE_LIT_CTX")
                .ok()
                .and_then(|v| v.parse().ok())
                .map(|v: u32| v.min(11))
                .unwrap_or(if level >= 4 { 8 } else { 4 }),
            true,
        ),
        Mode::Neutron | Mode::Hadron | Mode::BytePlane4 => (
            std::env::var("IMPLODE_LIT_CTX")
                .ok()
                .and_then(|v| v.parse().ok())
                .map(|v: u32| v.min(11))
                .unwrap_or(8),
            true,
        ),
    };
    ParseParams {
        mz,
        ldm,
        filter: Filter::None,
        lit_ctx_bits,
        two_pass,
        level: level.min(9),
        threads: 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seq {
    Lit(u8),
    New(u32, u32),
    Rep0(u32),
    Rep0Short(u32),
    Rep(u8, u32),
    Ldm(u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reps {
    v: [u32; REP_COUNT],
}

impl Reps {
    fn new() -> Reps {
        Reps { v: [1, 4, 8, 16] }
    }
    #[inline]
    fn update(&mut self, off: u32) {
        self.v[3] = self.v[2];
        self.v[2] = self.v[1];
        self.v[1] = self.v[0];
        self.v[0] = off;
    }
    #[inline]
    fn move_to_front(&mut self, k: usize) {
        if k == 0 {
            return;
        }
        let v = self.v[k];
        for j in (1..=k).rev() {
            self.v[j] = self.v[j - 1];
        }
        self.v[0] = v;
    }
    #[inline]
    fn index_of(&self, off: u32) -> Option<usize> {
        self.v.iter().position(|&r| r == off)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub literals: u64,
    pub matches: u64,
    pub rep_matches: u64,
    pub ldm_matches: u64,
    pub literal_bytes: u64,
    pub matched_bytes: u64,
    pub match_len_sum: u64,
    pub match_len_over64: u64,
    pub ldm_bytes: u64,
    pub stream_flag: u64,
    pub stream_lit: u64,
    pub stream_len: u64,
    pub stream_off: u64,
    pub stream_rep: u64,
    pub stream_low: u64,
    pub stream_bits: u64,
    pub off_low_hist: [u64; 16],
    pub rep_slot_hist: [u64; 4],
    pub new_len_sum: u64,
    pub new_count: u64,
    pub offset_bits: u64,
    pub coded_bytes: u64,
    pub stored_raw: bool,
}

struct Hist {
    flag: [u32; flags::N],
    lit: Vec<[u32; 256]>,
    len_new: [u32; LEN_ALPHABET],
    len_rep: [u32; LEN_ALPHABET],
    off: Vec<[u32; OFF_ALPHABET]>,
    off_low: [u32; 16],
    n_ctx: usize,
}

impl Hist {
    fn new(n_ctx: usize) -> Hist {
        Hist {
            flag: [0; flags::N],
            lit: vec![[0u32; 256]; n_ctx],
            len_new: [0; LEN_ALPHABET],
            len_rep: [0; LEN_ALPHABET],
            off: vec![[0u32; OFF_ALPHABET]; OFF_CTX_ROWS],
            off_low: [0; 16],
            n_ctx,
        }
    }

    #[inline]
    fn add(
        &mut self,
        s: &Seq,
        bits: u32,
        b1: u8,
        b2: u8,
        prev_was_lit: &mut bool,
        prev_off: &mut u32,
    ) {
        match *s {
            Seq::Lit(b) => {
                let ctx = lit_ctx(bits, *prev_was_lit, b1, b2);
                self.lit[ctx][b as usize] += 1;
                self.flag[flags::LIT as usize] += 1;
                *prev_was_lit = true;
            }
            Seq::New(len, off) => {
                self.flag[flags::MATCH_NEW as usize] += 1;
                self.add_len(len, false);
                let (code, low, _) = off_encode(off);
                self.off[off_ctx(*prev_off)][code] += 1;
                self.off_low[low as usize] += 1;
                *prev_off = off;
                *prev_was_lit = false;
            }
            Seq::Rep0(len) => {
                self.flag[flags::MATCH_REP0 as usize] += 1;
                self.add_len(len, true);
                *prev_was_lit = false;
            }
            Seq::Rep0Short(len) => {
                self.flag[flags::MATCH_REP0_SHORT as usize] += 1;
                self.add_len(len, true);
                *prev_was_lit = false;
            }
            Seq::Rep(k, len) => {
                let f = match k {
                    0 => flags::MATCH_REP0,
                    1 => flags::MATCH_REP1,
                    2 => flags::MATCH_REP2,
                    _ => flags::MATCH_REP3,
                };
                self.flag[f as usize] += 1;
                self.add_len(len, true);
                *prev_was_lit = false;
            }
            Seq::Ldm(len, off) => {
                self.flag[flags::MATCH_LDM as usize] += 1;
                self.add_len(len, false);
                let (code, low, _) = off_encode(off);
                self.off[off_ctx(*prev_off)][code] += 1;
                self.off_low[low as usize] += 1;
                *prev_off = off;
                *prev_was_lit = false;
            }
        }
    }

    #[inline]
    fn add_len(&mut self, len: u32, is_rep: bool) {
        if is_rep {
            self.len_rep[len_code(len)] += 1;
        } else {
            self.len_new[len_code(len)] += 1;
        }
    }
}

const fn lit_class(b: u8) -> u8 {
    match b {
        0x20 => 0,
        0x0A | 0x0D => 1,
        b'a'..=b'z' => 2,
        b'A'..=b'Z' => 3,
        b'0'..=b'9' => 4,
        b'.' | b',' | b';' | b':' | b'!' | b'?' | b'\'' | b'"' | b'-' | b'(' | b')' | b'['
        | b']' | b'/' => 5,
        0x21..=0x7E => 6,
        _ => 7,
    }
}

const LIT_CLASS_TABLE: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        t[i] = lit_class(i as u8);
        i += 1;
    }
    t
};

#[inline]
pub fn lit_ctx_legacy(bits: u32, prev_was_lit: bool, prev_byte: u8, prev_prev: u8) -> usize {
    if bits == 0 {
        return 0;
    }
    if bits <= 4 {
        let from_byte = if bits >= 2 {
            (prev_byte as usize) >> (9 - bits)
        } else {
            0
        };
        let from_flag = if prev_was_lit {
            1usize << (bits - 1)
        } else {
            0
        };
        return from_byte | from_flag;
    }
    let flag = if prev_was_lit { 1usize } else { 0 };
    let pp = (prev_prev as usize) >> 6;
    let pb = (prev_byte as usize) >> (8 - (bits - 3));
    flag | (pp << 1) | (pb << 3)
}

#[inline]
pub fn lit_ctx(bits: u32, prev_was_lit: bool, prev_byte: u8, prev_prev: u8) -> usize {
    if bits == 0 {
        return 0;
    }
    if bits <= 4 {
        let cls = LIT_CLASS_TABLE[prev_byte as usize] as usize;
        let from_class = if bits >= 2 { cls >> (4 - bits) } else { 0 };
        let from_flag = if prev_was_lit {
            1usize << (bits - 1)
        } else {
            0
        };
        return from_class | from_flag;
    }
    let flag = if prev_was_lit { 1usize } else { 0 };
    let pp = (prev_prev as usize) >> 6;
    let pb = (prev_byte as usize) >> (8 - (bits - 3));
    flag | (pp << 1) | (pb << 3)
}

struct Models {
    lit: Vec<Model>,
    flag: Model,
    len_new: Model,
    len_rep: Model,
    off: Vec<Model>,
    off_low: Model,
    price_flag: Vec<f64>,
    price_lit: Vec<f64>,
    price_len_new: Vec<f64>,
    price_len_rep: Vec<f64>,
    price_off_avg: Vec<f64>,
    price_off_low: Vec<f64>,
    n_ctx: usize,
    rec: Option<Box<RecPrice>>,
}

struct RecPrice {
    stride: usize,
    phase: usize,
    q: Vec<f64>,
    d: Vec<f64>,
}

impl RecPrice {
    fn build(seqs: &[Seq], start: usize, (stride, phase): (usize, usize)) -> RecPrice {
        let mut qh = vec![0u32; OFF_ALPHABET];
        let mut dh = vec![0u32; REC_CTXS * stride];
        let mut pos = 0usize;
        for s in seqs {
            match *s {
                Seq::Lit(_) => pos += 1,
                Seq::New(len, off) | Seq::Ldm(len, off) => {
                    let (q, d) = (off as usize / stride, off as usize % stride);
                    qh[off_encode((q as u32 + 1) << 4).0] += 1;
                    dh[rec_ctx((pos + phase) % stride, stride, q) * stride + d] += 1;
                    pos += len as usize;
                }
                Seq::Rep0(len) | Seq::Rep0Short(len) | Seq::Rep(_, len) => pos += len as usize,
            }
        }
        let cost = |n: u32, tot: u32, k: usize, a: f64| {
            -((n as f64 + a) / (tot as f64 + a * k as f64)).log2()
        };
        let qt = qh.iter().sum::<u32>();
        let q = (0..OFF_ALPHABET)
            .map(|c| cost(qh[c], qt, OFF_ALPHABET, 0.5) + off_extra_bits(c) as f64)
            .collect();
        let mut d = vec![0f64; REC_CTXS * stride];
        for c in 0..REC_CTXS {
            let row = &dh[c * stride..][..stride];
            let t = row.iter().sum::<u32>();
            for (k, &n) in row.iter().enumerate() {
                d[c * stride + k] = cost(n, t, stride, 0.1);
            }
        }
        let phase = (phase + stride - start % stride) % stride;
        RecPrice {
            stride,
            phase,
            q,
            d,
        }
    }

    #[inline]
    fn price(&self, pos: usize, off: u32) -> f64 {
        let (q, d) = (off as usize / self.stride, off as usize % self.stride);
        let c = rec_ctx((pos + self.phase) % self.stride, self.stride, q);
        self.q[off_encode((q as u32 + 1) << 4).0] + self.d[c * self.stride + d]
    }
}

impl Models {
    fn build(h: &Hist, dict: &[u8]) -> Models {
        let n_ctx = h.n_ctx;
        let mut global = [0u32; 256];
        if !dict.is_empty() {
            let step = (dict.len() / 4096).max(1);
            for &b in dict.iter().step_by(step) {
                global[b as usize] += 1;
            }
        }
        for ctx in &h.lit {
            for (g, c) in global.iter_mut().zip(ctx.iter()) {
                *g += c;
            }
        }
        let global_model = Model::from_histogram(256, &global);
        let mut lit = Vec::with_capacity(n_ctx);
        let mut price_lit = Vec::with_capacity(n_ctx * 256);
        for ctx in &h.lit {
            let total: u64 = ctx.iter().map(|&c| c as u64).sum();
            let (m, p) = if total == 0 {
                let mut p = Vec::with_capacity(256);
                for s in 0..256 {
                    p.push(global_model.price_bits(s));
                }
                (global_model.clone(), p)
            } else {
                let m = Model::from_histogram(256, ctx);
                let p: Vec<f64> = (0..256).map(|s| m.price_bits(s)).collect();
                (m, p)
            };
            price_lit.extend(p);
            lit.push(m);
        }

        let off_totals: Vec<u64> = h
            .off
            .iter()
            .map(|o| o.iter().map(|&c| c as u64).sum())
            .collect();
        let grand: u64 = off_totals.iter().sum();
        let mut off_models = Vec::with_capacity(OFF_CTX_ROWS);
        let mut price_off_avg = vec![0f64; OFF_ALPHABET];
        for (c, o) in h.off.iter().enumerate() {
            let m = Model::from_histogram(OFF_ALPHABET, o);
            if grand > 0 && off_totals[c] > 0 {
                let w = off_totals[c] as f64 / grand as f64;
                for s in 0..OFF_ALPHABET {
                    price_off_avg[s] += w * m.price_bits(s);
                }
            }
            off_models.push(m);
        }

        let flag = Model::from_histogram(flags::N, &h.flag);
        let len_new = Model::from_histogram(LEN_ALPHABET, &h.len_new);
        let len_rep = Model::from_histogram(LEN_ALPHABET, &h.len_rep);
        let off_low = Model::from_histogram(16, &h.off_low);
        let price_off_low: Vec<f64> = (0..16).map(|s| off_low.price_bits(s)).collect();
        let price_flag: Vec<f64> = (0..flags::N).map(|s| flag.price_bits(s)).collect();
        let price_len_new: Vec<f64> = (0..LEN_ALPHABET).map(|s| len_new.price_bits(s)).collect();
        let price_len_rep: Vec<f64> = (0..LEN_ALPHABET).map(|s| len_rep.price_bits(s)).collect();

        Models {
            lit,
            flag,
            len_new,
            len_rep,
            off: off_models,
            off_low,
            price_flag,
            price_lit,
            price_len_new,
            price_len_rep,
            price_off_avg,
            price_off_low,
            n_ctx,
            rec: None,
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        self.write_lit(out);
        self.write_tail(out);
    }

    fn write_lit(&self, out: &mut Vec<u8>) {
        put_varint(out, self.n_ctx as u64);
        for m in &self.lit {
            m.write(out);
        }
    }

    fn write_tail(&self, out: &mut Vec<u8>) {
        self.flag.write(out);
        self.len_new.write(out);
        self.len_rep.write(out);
        for m in &self.off {
            m.write(out);
        }
        self.off_low.write(out);
    }
}

impl Models {
    #[inline]
    fn price_lit(&self, ctx: usize, b: u8) -> f64 {
        self.price_lit[ctx * 256 + b as usize]
    }

    #[inline]
    fn price_len_new(&self, len: u32) -> f64 {
        let c = len_code(len);
        self.price_len_new[c] + len_extra_bits(c) as f64
    }

    #[inline]
    fn price_len_rep(&self, len: u32) -> f64 {
        let c = len_code(len);
        self.price_len_rep[c] + len_extra_bits(c) as f64
    }

    #[inline]
    fn price_off(&self, off: u32) -> f64 {
        let (code, low, _) = off_encode(off);
        self.price_off_avg[code] + self.price_off_low[low as usize] + off_extra_bits(code) as f64
    }

    #[inline]
    fn price_new(&self, len: u32, off: u32) -> f64 {
        self.price_flag[flags::MATCH_NEW as usize] + self.price_len_new(len) + self.price_off(off)
    }

    #[inline]
    fn price_off_at(&self, off: u32, pos: usize) -> f64 {
        match &self.rec {
            None => self.price_off(off),
            Some(r) => r.price(pos, off),
        }
    }

    #[inline]
    fn price_ldm(&self, len: u32, off: u32) -> f64 {
        self.price_flag[flags::MATCH_LDM as usize] + self.price_len_new(len) + self.price_off(off)
    }

    #[inline]
    fn price_rep(&self, len: u32, k: usize) -> f64 {
        let f = if k == 0 {
            if len_code(len) < 16 {
                self.price_flag[flags::MATCH_REP0_SHORT as usize]
            } else {
                self.price_flag[flags::MATCH_REP0 as usize]
            }
        } else {
            self.price_flag[flags::MATCH_REP1 as usize + (k - 1)]
        };
        f + self.price_len_rep(len)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GenericTextBinaryPipeline {
    pub level: u8,
    pub threads: usize,
    pub lit_ctx_override: Option<u32>,
    pub fast_backend: bool,
}

#[derive(Debug, Clone)]
pub struct ChunkResult {
    pub payload: Vec<u8>,
    pub stats: Stats,
    pub flag_bits: u8,
}

impl GenericTextBinaryPipeline {
    pub fn new(level: u8) -> Self {
        GenericTextBinaryPipeline {
            level,
            threads: 1,
            lit_ctx_override: None,
            fast_backend: false,
        }
    }

    pub fn compress_chunk(
        &self,
        data: &[u8],
        dict: &Dictionary,
        mode: Mode,
        total: usize,
    ) -> Result<ChunkResult> {
        self.compress_chunk_with(data, dict, mode, total, Filter::None)
    }

    pub fn compress_chunk_with(
        &self,
        data: &[u8],
        dict: &Dictionary,
        mode: Mode,
        total: usize,
        filter: Filter,
    ) -> Result<ChunkResult> {
        let lz = self.compress_chunk_lz(data, dict, mode, total, filter)?;
        if mode == Mode::Hadron && !self.fast_backend && !data.is_empty() {
            let cm = kzx::compress_with(data, kzx::Profile::Generic, CM_MEM_LOG2)
                .map_err(|e| Error::Format(format!("cm encode: {e:?}")))?;
            if cm.len() + 2 < lz.payload.len() {
                let mut payload = Vec::with_capacity(cm.len() + 2);
                payload.push(Backend::Cm as u8);
                payload.push(CHUNK_VERSION);
                payload.extend_from_slice(&cm);
                return Ok(ChunkResult {
                    stats: Stats {
                        coded_bytes: payload.len() as u64,
                        ..Default::default()
                    },
                    payload,
                    flag_bits: 0,
                });
            }
        }
        Ok(lz)
    }

    fn compress_chunk_lz(
        &self,
        data: &[u8],
        dict: &Dictionary,
        mode: Mode,
        total: usize,
        filter: Filter,
    ) -> Result<ChunkResult> {
        const CTX_TRIAL_MAX: usize = 512 << 10;
        if ((mode == Mode::Neutron && self.level >= 4) || (mode == Mode::Hadron && self.level >= 2))
            && !self.fast_backend
            && data.len() <= CTX_TRIAL_MAX
            && std::env::var_os("IMPLODE_LIT_CTX").is_none()
            && self.lit_ctx_override.is_none()
        {
            let mut best: Option<ChunkResult> = None;
            for bits in [4u32, 6, 8] {
                let r =
                    self.compress_chunk_bits(data, dict, mode, total, filter.clone(), Some(bits))?;
                if best
                    .as_ref()
                    .is_none_or(|b| r.payload.len() < b.payload.len())
                {
                    best = Some(r);
                }
            }
            return Ok(best.expect("context trial always runs"));
        }
        self.compress_chunk_bits(data, dict, mode, total, filter, self.lit_ctx_override)
    }

    fn compress_chunk_bits(
        &self,
        data: &[u8],
        dict: &Dictionary,
        mode: Mode,
        total: usize,
        filter: Filter,
        bits_override: Option<u32>,
    ) -> Result<ChunkResult> {
        let mut params = parse_params(mode, self.level, total);
        params.filter = filter;
        params.threads = self.threads;
        if matches!(mode, Mode::Neutron | Mode::Hadron) && self.level >= 2 && is_270_record(data) {
            params.mz.depth = 44;
            params.mz.nice_len = 64;
        }
        if let Some(bits) = bits_override {
            params.lit_ctx_bits = bits;
        }
        if self.fast_backend {
            params.lit_ctx_bits = 0;
            params.mz.hash_len = params.mz.min_match;
        }

        if data.is_empty() {
            return Ok(ChunkResult {
                payload: stored_payload(data),
                stats: Stats {
                    stored_raw: true,
                    coded_bytes: 2,
                    ..Default::default()
                },
                flag_bits: 0,
            });
        }

        let buf = buf_of(&params.filter, data, dict);
        let start = dict.payload.len();
        let (seqs, models, dt_hist, dt_parse) = if uses_optimal(mode, params.level) {
            let t_hist = std::time::Instant::now();
            let est = estimate_seqs(&buf, start, &params);
            let mut models = Models::build(
                &hist_of_seqs(&buf, start, &est, params.lit_ctx_bits),
                &dict.payload,
            );
            if matches!(mode, Mode::Neutron | Mode::Hadron)
                && !NO_EXT.with(|c| c.get())
                && std::env::var_os("IMPLODE_NO_REC_PARSE").is_none()
            {
                models.rec =
                    record_stride(&buf[start..]).map(|r| Box::new(RecPrice::build(&est, start, r)));
            }
            let dt_hist = t_hist.elapsed();
            let t_parse = std::time::Instant::now();
            let seqs = parse(&buf, start, &params, mode, Some(&models));
            (seqs, models, dt_hist, t_parse.elapsed())
        } else {
            let t_hist = std::time::Instant::now();
            let provisional;
            let prices = if mode == Mode::Fast {
                None
            } else {
                let prefix_end = (start + PROVISIONAL_PREFIX).min(buf.len());
                provisional = Models::build(
                    &estimate_hist(&buf[..prefix_end], start, &params),
                    &dict.payload,
                );
                Some(&provisional)
            };
            let dt_hist = t_hist.elapsed();
            let t_parse = std::time::Instant::now();
            let seqs = parse(&buf, start, &params, mode, prices);
            let models = Models::build(
                &hist_of_seqs(&buf, start, &seqs, params.lit_ctx_bits),
                &dict.payload,
            );
            (seqs, models, dt_hist, t_parse.elapsed())
        };
        if crate::stream::cancel_requested() {
            return Err(crate::Error::Cancelled);
        }
        let mut stats = Stats::default();
        collect_stats(&seqs, &mut stats);

        if self.fast_backend {
            let mut body = fastlz::encode(&seqs, &buf, start);
            if uses_optimal(mode, params.level) {
                let refit = Models::build(
                    &hist_of_seqs(&buf, start, &seqs, params.lit_ctx_bits),
                    &dict.payload,
                );
                let seqs2 = parse(&buf, start, &params, mode, Some(&refit));
                let body2 = fastlz::encode(&seqs2, &buf, start);
                if body2.len() < body.len() {
                    body = body2;
                }
            }
            let mut payload = vec![Backend::Fast as u8, CHUNK_VERSION];
            put_varint(&mut payload, data.len() as u64);
            put_varint(&mut payload, dict.payload.len() as u64);
            write_filter_header(&params.filter, &mut payload);
            payload.extend_from_slice(&body);
            if payload.len() >= data.len() + 2 {
                payload = stored_payload(data);
                stats.stored_raw = true;
            }
            stats.coded_bytes = payload.len() as u64;
            return Ok(ChunkResult {
                payload,
                stats,
                flag_bits: 0,
            });
        }

        let move_bits = chunk_move_bits();
        let t_enc = std::time::Instant::now();
        let streams = encode(
            &seqs,
            &models,
            params.lit_ctx_bits,
            &buf,
            start,
            &mut stats,
            mode,
            move_bits,
        )?;
        let mut payload = assemble(
            &streams,
            &models,
            &params,
            seqs.len(),
            data.len(),
            dict.payload.len(),
        );
        let mut q2_gain = 0.0f64;
        if ((mode == Mode::Hadron && params.level >= 2)
            || (mode == Mode::Neutron && params.level >= 4))
            && buf.len() - start >= Q3_MIN_BYTES
            && std::env::var_os("IMPLODE_NO_Q2").is_none()
        {
            let m2 = Models::build(
                &hist_of_seqs(&buf, start, &seqs, params.lit_ctx_bits),
                &dict.payload,
            );
            let mut st2 = Stats::default();
            let stm2 = encode(
                &seqs,
                &m2,
                params.lit_ctx_bits,
                &buf,
                start,
                &mut st2,
                mode,
                move_bits,
            )?;
            let pl2 = assemble(
                &stm2,
                &m2,
                &params,
                seqs.len(),
                data.len(),
                dict.payload.len(),
            );
            let (a, b) = (
                payload.len() + streams.ext_saved,
                pl2.len() + stm2.ext_saved,
            );
            q2_gain = a.saturating_sub(b) as f64 / a as f64;
            if pl2.len() < payload.len() {
                stats = st2;
                payload = pl2;
            }
            if std::env::var("IMPLODE_Q3_TRACE").is_ok() {
                eprintln!(
                    "q2 refit: {:.3}% (payload {} B)",
                    q2_gain * 100.0,
                    payload.len()
                );
            }
        }
        let neutron_gate: f64 = std::env::var("IMPLODE_N_Q3_GATE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0002);
        let q3_worth_it = (mode == Mode::Hadron
            && params.level >= 2
            && (is_270_record(data)
                || matches!(
                    params.filter,
                    Filter::PrefixSplit { width: 17, .. }
                        | Filter::PrefixTranspose { width: 17, .. }
                )
                || q2_gain >= neutron_gate))
            || q2_gain >= Q3_Q2_GATE
            || std::env::var_os("IMPLODE_Q3_FORCE").is_some();
        if q3_worth_it
            && ((mode == Mode::Hadron && params.level >= 2)
                || (mode == Mode::Neutron && params.level >= 4))
            && buf.len() - start >= Q3_MIN_BYTES
            && std::env::var_os("IMPLODE_NO_Q3").is_none()
        {
            let max_iters: usize = std::env::var("IMPLODE_Q3_ITERS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(if params.level >= MAX_EFFORT_LEVEL {
                    Q3_MAX_ITERS
                } else {
                    Q3_DEFAULT_ITERS
                });
            let min_gain: f64 = std::env::var("IMPLODE_Q3_MIN_GAIN")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(Q3_MIN_GAIN);
            let patience: usize = std::env::var("IMPLODE_Q3_PATIENCE")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(Q3_PATIENCE);
            let trace = std::env::var_os("IMPLODE_Q3_TRACE").is_some();
            let mut cur_seqs = seqs;
            let mut best = payload.len();
            let mut n = 0usize;
            let mut low_gain = 0usize;
            while n < max_iters {
                n += 1;
                let m = Models::build(
                    &hist_of_seqs(&buf, start, &cur_seqs, params.lit_ctx_bits),
                    &dict.payload,
                );
                let s = parse(&buf, start, &params, mode, Some(&m));
                let mut st = Stats::default();
                collect_stats(&s, &mut st);
                let stm = encode(
                    &s,
                    &m,
                    params.lit_ctx_bits,
                    &buf,
                    start,
                    &mut st,
                    mode,
                    move_bits,
                )?;
                let pl = assemble(&stm, &m, &params, s.len(), data.len(), dict.payload.len());
                let len = pl.len();
                let gain = if best > 0 {
                    (best as f64 - len as f64) / best as f64
                } else {
                    0.0
                };
                if trace {
                    eprintln!("q3 iter {n}: {len} B (gain {:+.3}%)", gain * 100.0);
                }
                if len < best {
                    stats = st;
                    payload = pl;
                    best = len;
                }
                cur_seqs = s;
                if gain < min_gain {
                    low_gain += 1;
                    if low_gain >= patience {
                        break;
                    }
                } else {
                    low_gain = 0;
                }
            }
        }
        let dt_enc = t_enc.elapsed();
        if std::env::var("IMPLODE_PROFILE").is_ok() {
            eprintln!(
                "[profile] mode={:?} bytes={} hist={:.1}ms parse={:.1}ms encode={:.1}ms",
                mode,
                data.len(),
                dt_hist.as_secs_f64() * 1e3,
                dt_parse.as_secs_f64() * 1e3,
                dt_enc.as_secs_f64() * 1e3
            );
        }
        stats.coded_bytes = payload.len() as u64;

        if payload.len() >= data.len() {
            let stats = Stats {
                stored_raw: true,
                coded_bytes: data.len() as u64 + 2,
                ..stats
            };
            return Ok(ChunkResult {
                payload: stored_payload(data),
                stats,
                flag_bits: 0,
            });
        }

        let mut flag_bits = params.filter.flag_bits();
        if stats.ldm_matches > 0 {
            flag_bits |= crate::format::flag::LDM_USED;
        }
        if matches!(mode, Mode::Neutron | Mode::Hadron) {
            flag_bits |= crate::format::flag::OPTIMAL_PARSE;
        }
        Ok(ChunkResult {
            payload,
            stats,
            flag_bits,
        })
    }

    pub fn decompress_chunk(&self, payload: &[u8], dict: &Dictionary) -> Result<(Vec<u8>, Stats)> {
        decode_chunk(payload, dict)
    }
}

impl crate::pipeline::ContentPipeline for GenericTextBinaryPipeline {
    fn name(&self) -> &'static str {
        "generic"
    }

    fn preprocess<'a>(
        &self,
        data: &'a [u8],
        _mode: Mode,
        _lossy: Option<crate::pipeline::LossyParams>,
    ) -> Result<std::borrow::Cow<'a, [u8]>> {
        Ok(std::borrow::Cow::Borrowed(data))
    }

    fn postprocess(&self, data: Vec<u8>) -> Result<Vec<u8>> {
        Ok(data)
    }

    fn prefilter(&self, data: &[u8]) -> Filter {
        self.prefilter_candidates(data)
            .into_iter()
            .next()
            .unwrap_or(Filter::None)
    }

    fn prefilter_candidates(&self, data: &[u8]) -> Vec<Filter> {
        const SAMPLE: usize = 64 << 10;
        const MAX_WIDTH: u32 = 32;
        let mut candidates: Vec<Filter> = Vec::new();
        if crate::filters::even_odd_gate(data).is_some() {
            let head = &data[..data.len().min(SAMPLE)];
            let split = crate::filters::Filter::EvenOdd.apply(head);
            candidates.push(Filter::Deint(Box::new(Filter::None)));
            if let Some(f) = crate::filters::csv_transpose_gate(&split) {
                candidates.push(Filter::Deint(Box::new(f)));
            }
            if let Some(f) = crate::filters::prefix_split_gate(&split) {
                candidates.push(Filter::Deint(Box::new(f)));
            }
            if let Some(f) = crate::filters::log_template_gate(&split) {
                candidates.push(Filter::Deint(Box::new(f)));
            }
            if let Some(f) = crate::filters::indent_strip_gate(&split) {
                candidates.push(Filter::Deint(Box::new(f)));
            }
            return candidates;
        }
        if let Some(f) = crate::filters::csv_transpose_gate(data) {
            candidates.push(f);
            if let Some(f) = crate::filters::num_delta_gate(data) {
                candidates.push(f);
            }
        }
        if let Some(f) = crate::filters::prefix_split_gate(data) {
            candidates.push(f);
        }
        if let Some(f) = crate::filters::log_template_gate(data) {
            candidates.push(f);
        }
        if let Some(f) = crate::filters::indent_strip_gate(data) {
            candidates.push(f);
        }
        if let Some(f) = crate::filters::x86_bcj_gate(data) {
            candidates.push(f);
        }
        if let Some(f) = crate::filters::word_dict_gate(data) {
            candidates.push(f);
        }
        if numbers_gate(&data[..data.len().min(SAMPLE)]).is_none() {
            return candidates;
        }
        let mut max_run = 0u32;
        let mut i = 0usize;
        while i < data.len() {
            if data[i].is_ascii_digit() {
                let mut j = i + 1;
                while j < data.len() && data[j].is_ascii_digit() {
                    j += 1;
                }
                max_run = max_run.max((j - i) as u32);
                i = j;
            } else {
                i += 1;
            }
        }
        let width = max_run.clamp(2, MAX_WIDTH);
        if let Some(f) = crate::filters::transpose_filter(data, width) {
            candidates.push(f);
        }
        candidates.push(Filter::Numbers(width));
        candidates
    }
}

fn numbers_gate(probe: &[u8]) -> Option<u32> {
    const MIN_DIGIT_FRAC: f64 = 0.02;
    const MIN_AVG_RUN: f64 = 2.0;
    if probe.is_empty() {
        return None;
    }
    let mut digits = 0u64;
    let mut runs = 0u64;
    let mut max_run = 0u32;
    let mut i = 0usize;
    while i < probe.len() {
        if probe[i].is_ascii_digit() {
            let mut j = i + 1;
            while j < probe.len() && probe[j].is_ascii_digit() {
                j += 1;
            }
            let len = (j - i) as u32;
            digits += len as u64;
            runs += 1;
            max_run = max_run.max(len);
            i = j;
        } else {
            i += 1;
        }
    }
    if runs == 0 {
        return None;
    }
    let frac = digits as f64 / probe.len() as f64;
    let avg = digits as f64 / runs as f64;
    if frac >= MIN_DIGIT_FRAC && avg >= MIN_AVG_RUN {
        Some(max_run)
    } else {
        None
    }
}

fn buf_of(filter: &Filter, data: &[u8], dict: &Dictionary) -> Vec<u8> {
    let filtered = filter.apply(data);
    let mut buf = Vec::with_capacity(dict.payload.len() + filtered.len());
    buf.extend_from_slice(&dict.payload);
    buf.extend_from_slice(&filtered);
    buf
}

fn collect_stats(seqs: &[Seq], stats: &mut Stats) {
    for s in seqs {
        match *s {
            Seq::Lit(_) => {
                stats.literals += 1;
                stats.literal_bytes += 1;
            }
            Seq::New(len, off) => {
                stats.matches += 1;
                stats.matched_bytes += len as u64;
                stats.match_len_sum += len as u64;
                stats.match_len_over64 += (len > 64) as u64;
                stats.offset_bits += offset_cost_bits(off);
                stats.off_low_hist[(off & 15) as usize] += 1;
                stats.new_len_sum += len as u64;
                stats.new_count += 1;
            }
            Seq::Rep0(len) | Seq::Rep0Short(len) => {
                stats.matches += 1;
                stats.rep_matches += 1;
                stats.matched_bytes += len as u64;
                stats.match_len_sum += len as u64;
                stats.match_len_over64 += (len > 64) as u64;
                stats.rep_slot_hist[0] += 1;
            }
            Seq::Rep(k, len) => {
                stats.matches += 1;
                stats.rep_matches += 1;
                stats.matched_bytes += len as u64;
                stats.match_len_sum += len as u64;
                stats.match_len_over64 += (len > 64) as u64;
                stats.rep_slot_hist[(k as usize).min(3)] += 1;
            }
            Seq::Ldm(len, off) => {
                stats.matches += 1;
                stats.ldm_matches += 1;
                stats.ldm_bytes += len as u64;
                stats.match_len_sum += len as u64;
                stats.match_len_over64 += (len > 64) as u64;
                stats.offset_bits += offset_cost_bits(off);
                stats.off_low_hist[(off & 15) as usize] += 1;
            }
        }
    }
}

#[inline]
fn offset_cost_bits(off: u32) -> u64 {
    let (code, _, _) = off_encode(off);
    (OFF_LOW_BITS + off_extra_bits(code)) as u64
}

const CM_MEM_LOG2: u8 = 22;

fn stored_payload(data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(data.len() + 2);
    v.push(Backend::Store as u8);
    v.push(CHUNK_VERSION);
    v.extend_from_slice(data);
    v
}

fn hist_of_seqs(buf: &[u8], start: usize, seqs: &[Seq], lit_ctx_bits: u32) -> Hist {
    let mut h = Hist::new(1usize << lit_ctx_bits);
    let mut prev_was_lit = false;
    let mut prev_off = 1u32;
    let mut pos = start;
    for s in seqs {
        let b1 = if pos > 0 { buf[pos - 1] } else { 0 };
        let b2 = if pos > 1 { buf[pos - 2] } else { 0 };
        h.add(s, lit_ctx_bits, b1, b2, &mut prev_was_lit, &mut prev_off);
        pos += match *s {
            Seq::Lit(_) => 1,
            Seq::New(len, _)
            | Seq::Rep0(len)
            | Seq::Rep0Short(len)
            | Seq::Rep(_, len)
            | Seq::Ldm(len, _) => len as usize,
        };
    }
    h
}

fn estimate_hist(buf: &[u8], start: usize, params: &ParseParams) -> Hist {
    hist_of_seqs(
        buf,
        start,
        &estimate_seqs(buf, start, params),
        params.lit_ctx_bits,
    )
}

fn estimate_seqs(buf: &[u8], start: usize, params: &ParseParams) -> Vec<Seq> {
    let cheap = ParseParams {
        mz: MatchConfig {
            depth: params
                .mz
                .depth
                .min(if params.two_pass && params.filter.is_none() {
                    6
                } else {
                    2
                }),
            chain3: false,
            nice_len: u32::MAX,
            hash_len: 8,
            ..params.mz
        },
        ldm: LdmConfig::OFF,
        filter: params.filter.clone(),
        lit_ctx_bits: params.lit_ctx_bits,
        two_pass: params.two_pass,
        level: params.level,
        threads: 1,
    };
    parse_greedy(buf, start, &cheap, false, None)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    New(u32),
    Rep(usize),
    Ldm(u32),
}

fn make_match_finder(
    buf: &[u8],
    start: usize,
    end: usize,
    cfg: MatchConfig,
) -> Box<dyn MatchFinderBase<'_> + '_> {
    match cfg.parse {
        Parse::MultiHash => Box::new(MultiHashMatchFinder::new(buf, start, end, cfg)),
        _ => Box::new(MatchFinder::new(buf, start, end, cfg)),
    }
}

const PARALLEL_HISTORY: usize = 64 << 10;

const SHORT_PRICE_LEN: u32 = 8;

const REP_PRIORITY_MIN: u32 = 16;

fn rep_dense(seqs: &[Seq]) -> bool {
    let mut reps = 0u32;
    let mut n = 0u32;
    for s in seqs.iter().rev().take(64) {
        match s {
            Seq::Lit(_) => continue,
            Seq::Rep0(_) | Seq::Rep0Short(_) | Seq::Rep(_, _) => {
                reps += 1;
                n += 1;
            }
            _ => {
                n += 1;
            }
        }
        if n == 16 {
            break;
        }
    }
    n == 16 && reps >= 12
}

fn new_match_beats_literals(
    models: &Models,
    bits: u32,
    buf: &[u8],
    pos: usize,
    len: u32,
    off: u32,
    prev_was_lit: bool,
    prev_off: u32,
) -> bool {
    let mut lcost = 0.0;
    let mut pb = if pos > 0 { buf[pos - 1] } else { 0 };
    let mut ppb = if pos > 1 { buf[pos - 2] } else { 0 };
    let mut pwl = prev_was_lit;
    for k in 0..len as usize {
        let b = buf[pos + k];
        lcost += models.price_lit(lit_ctx(bits, pwl, pb, ppb), b);
        ppb = pb;
        pb = b;
        pwl = true;
    }
    let (ocode, olow, _) = off_encode(off);
    let mcost = models.price_flag[flags::MATCH_NEW as usize]
        + models.price_len_new(len)
        + models.off[off_ctx(prev_off)].price_bits(ocode)
        + models.price_off_low[olow as usize]
        + off_extra_bits(ocode) as f64;
    mcost < lcost
}

fn parse_greedy(
    buf: &[u8],
    start: usize,
    params: &ParseParams,
    lazy: bool,
    prices: Option<&Models>,
) -> Vec<Seq> {
    let end = buf.len();
    if end <= start {
        return Vec::new();
    }
    let wins = greedy_windows(end - start, params.threads);
    if wins <= 1 {
        return parse_greedy_range(buf, start, end, start, params, lazy, true, prices);
    }
    let mut per = (end - start).div_ceil(wins);
    const ALIGN: usize = 64 << 10;
    per = per.next_multiple_of(ALIGN);
    let mut spans = Vec::with_capacity(wins);
    let mut off = start;
    while off < end {
        let len = per.min(end - off);
        spans.push((off, off + len));
        off += len;
    }
    let span_bounds = spans.clone();
    let mut seqs: Vec<Seq> = spans
        .into_par_iter()
        .enumerate()
        .map(|(i, (ws, we))| {
            let mut wp = params.clone();
            wp.ldm = LdmConfig::OFF;
            let hist = if i == 0 {
                ws
            } else {
                ws.saturating_sub(PARALLEL_HISTORY).max(start)
            };
            parse_greedy_range(buf, ws, we, hist, &wp, lazy, false, prices)
        })
        .collect::<Vec<_>>()
        .concat();
    repair_window_reps(&mut seqs, &span_bounds, start);
    seqs
}

fn repair_window_reps(seqs: &mut [Seq], spans: &[(usize, usize)], start: usize) {
    let mut global = Reps::new();
    let mut local = Reps::new();
    let mut span_idx = 0usize;
    let mut pos = start;
    for s in seqs.iter_mut() {
        while span_idx + 1 < spans.len() && pos >= spans[span_idx].1 {
            span_idx += 1;
            local = Reps::new();
        }
        match *s {
            Seq::Lit(_) => {}
            Seq::New(len, off) => {
                global.update(off);
                local.update(off);
                let _ = len;
            }
            Seq::Rep0(len) | Seq::Rep0Short(len) => {
                let want = local.v[0];
                if global.v[0] != want {
                    *s = Seq::New(len, want);
                    global.update(want);
                }
            }
            Seq::Rep(k, len) => {
                let want = local.v[k as usize];
                if global.v[k as usize] != want {
                    *s = Seq::New(len, want);
                    global.update(want);
                    local.move_to_front(k as usize);
                } else {
                    global.move_to_front(k as usize);
                    local.move_to_front(k as usize);
                }
            }
            Seq::Ldm(_, _) => {}
        }
        pos += match *s {
            Seq::Lit(_) => 1,
            Seq::New(l, _) | Seq::Rep0(l) | Seq::Rep0Short(l) | Seq::Rep(_, l) | Seq::Ldm(l, _) => {
                l as usize
            }
        };
    }
}

fn greedy_windows(len: usize, threads: usize) -> usize {
    const PARALLEL_WINDOW_MIN: usize = 512 << 10;
    const PARALLEL_WINDOW_SIZE: usize = 256 << 10;
    const PARALLEL_WINDOW_MAX: usize = 12;
    if threads <= 1 || len < PARALLEL_WINDOW_MIN {
        return 1;
    }
    threads
        .min(PARALLEL_WINDOW_MAX)
        .min(len / PARALLEL_WINDOW_SIZE)
        .max(1)
}

fn parse_greedy_range(
    buf: &[u8],
    start: usize,
    end: usize,
    hist: usize,
    params: &ParseParams,
    lazy: bool,
    use_ldm: bool,
    prices: Option<&Models>,
) -> Vec<Seq> {
    let mut seqs = Vec::new();
    if end <= start {
        return seqs;
    }
    let mut mf = make_match_finder(buf, start, end, params.mz);
    mf.prime_dictionary();
    {
        let mm = params.mz.min_match as usize;
        let mut p = hist.min(start);
        while p + mm <= start {
            mf.advance(p);
            p += 1;
        }
    }
    let ldm_worth_it = end > params.mz.window as usize;
    let mut ldm = if use_ldm && params.ldm.enabled && ldm_worth_it {
        let l = Ldm::new(buf, start, end, params.ldm);
        if l.looks_promising() {
            Some(l)
        } else {
            None
        }
    } else {
        None
    };

    let min_match = params.mz.min_match as usize;
    let insert_stride: usize = std::env::var("IMPLODE_INSERT_STRIDE")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 8);
    const LONG_MATCH_STRIDE_MIN: usize = 32;
    let mut reps = Reps::new();
    let mut pos = start;
    let mut prev_was_lit = false;
    let mut prev_off = 1u32;
    let pprof = std::env::var("IMPLODE_PARSE_PROFILE").is_ok();
    let mut t_adv = 0u64;
    let mut t_rep = 0u64;
    let mut t_walk_ldm = 0u64;
    let mut t_walk_chain = 0u64;
    let mut t_choice = 0u64;
    let mut t_lazy = 0u64;
    let mut t_consume_emit = 0u64;
    let mut t_consume_catch = 0u64;
    let mut t_total = 0u64;
    let mut t_prev = if pprof {
        Some(std::time::Instant::now())
    } else {
        None
    };
    #[inline]
    fn ns(t0: std::time::Instant) -> u64 {
        t0.elapsed().as_nanos() as u64
    }

    while pos < end {
        if pos & 0x3FFF == 0 && crate::stream::cancel_requested() {
            return Vec::new();
        }
        if let Some(t) = t_prev {
            let n = std::time::Instant::now();
            t_total += n.duration_since(t).as_nanos() as u64;
            t_prev = Some(n);
        }
        let t0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };
        mf.advance(pos);
        if let Some(l) = ldm.as_mut() {
            l.advance_to(pos);
        }
        if pprof {
            t_adv += ns(t0.unwrap());
        }
        let t0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };
        let rep_lens = rep_lengths(buf, pos, end, &reps, min_match);
        if pprof {
            t_rep += ns(t0.unwrap());
        }
        let t0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };
        let ldm_hit = ldm
            .as_ref()
            .and_then(|l| l.find(pos))
            .filter(|m| m.len as usize >= min_match);
        if pprof {
            t_walk_ldm += ns(t0.unwrap());
        }
        let t0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };
        let mf_hit = mf.best_match(pos).filter(|m| m.len as usize >= min_match);
        if pprof {
            t_walk_chain += ns(t0.unwrap());
        }
        let t_choice0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };

        let mut rep_best: Option<(u32, usize)> = None;
        let mut choice: Option<(u32, Kind)> = None;
        for (i, &l) in rep_lens.iter().enumerate() {
            if l > 0 && choice.as_ref().is_none_or(|(bl, _)| l > *bl) {
                choice = Some((l, Kind::Rep(i)));
                rep_best = Some((l, i));
            }
        }
        if let Some(m) = ldm_hit {
            if choice
                .as_ref()
                .is_none_or(|(bl, k)| m.len > *bl || (m.len == *bl && matches!(k, Kind::New(_))))
            {
                choice = Some((m.len, Kind::Ldm(m.offset)));
            }
        }
        if let Some(m) = mf_hit {
            let priced_out = prices.is_some_and(|models| {
                m.len < SHORT_PRICE_LEN
                    && !new_match_beats_literals(
                        models,
                        params.lit_ctx_bits,
                        buf,
                        pos,
                        m.len,
                        m.offset,
                        prev_was_lit,
                        prev_off,
                    )
            });
            if !priced_out
                && choice.as_ref().is_none_or(|(bl, k)| {
                    m.len > *bl || (m.len == *bl && matches!(k, Kind::Rep(_)))
                })
            {
                choice = Some((m.len, Kind::New(m.offset)));
            }
        }

        if let (Some((rlen, rslot)), Some((nlen, Kind::New(noff)))) = (rep_best, choice) {
            if rlen >= REP_PRIORITY_MIN
                && nlen >= rlen
                && prices.is_some_and(|models| {
                    models.price_rep(rlen, rslot) < models.price_new(nlen, noff) && rep_dense(&seqs)
                })
            {
                choice = Some((rlen, Kind::Rep(rslot)));
            }
        }

        if pprof {
            t_choice += ns(t_choice0.unwrap());
        }
        let t_lazy0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };
        if lazy {
            if let Some((len, _)) = choice {
                if len < 4 * min_match as u32 && pos + 1 + min_match <= end {
                    let gain = params.mz.lazy_min_gain.max(1);
                    let mut divert = false;
                    for step in 1..=params.mz.lazy_ahead.max(1) {
                        let ahead = pos + step as usize;
                        if ahead + min_match > end {
                            break;
                        }
                        let rl = rep_lengths(buf, ahead, end, &reps, min_match);
                        let mut ahead_best = rl
                            .iter()
                            .enumerate()
                            .filter(|(_, l)| **l > 0)
                            .map(|(i, l)| (*l, Kind::Rep(i)))
                            .max_by_key(|(l, _)| *l);
                        if let Some(m) = ldm.as_ref().and_then(|l| l.find(ahead)) {
                            if ahead_best.as_ref().is_none_or(|(bl, _)| m.len > *bl) {
                                ahead_best = Some((m.len, Kind::Ldm(m.offset)));
                            }
                        }
                        if let Some(m) = mf.best_match(ahead) {
                            if m.len as usize >= min_match
                                && ahead_best.as_ref().is_none_or(|(bl, _)| m.len > *bl)
                            {
                                ahead_best = Some((m.len, Kind::New(m.offset)));
                            }
                        }
                        if let Some((alen, _)) = ahead_best {
                            if alen >= len + gain {
                                divert = true;
                                break;
                            }
                        }
                    }
                    if divert {
                        seqs.push(Seq::Lit(buf[pos]));
                        prev_was_lit = true;
                        pos += 1;
                        if let Some(t) = t_lazy0 {
                            t_lazy += ns(t);
                        }
                        continue;
                    }
                }
            }
        }
        if let Some(t) = t_lazy0 {
            t_lazy += ns(t);
        }
        let t_consume0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };

        let Some((len, kind)) = choice else {
            seqs.push(Seq::Lit(buf[pos]));
            prev_was_lit = true;
            pos += 1;
            if pprof {
                t_consume_emit += ns(t_consume0.unwrap());
            }
            continue;
        };
        let len = (len as usize).min(end - pos) as u32;
        if len < min_match as u32 {
            seqs.push(Seq::Lit(buf[pos]));
            prev_was_lit = true;
            pos += 1;
            if pprof {
                t_consume_emit += ns(t_consume0.unwrap());
            }
            continue;
        }
        match kind {
            Kind::New(off) => {
                let used = push_new_greedy(
                    &mut seqs,
                    &mut reps,
                    buf,
                    pos,
                    end,
                    len,
                    off,
                    min_match as u32,
                );
                prev_was_lit = false;
                prev_off = off;
                let t_catch0 = if pprof {
                    Some(std::time::Instant::now())
                } else {
                    None
                };
                let step = if used as usize >= LONG_MATCH_STRIDE_MIN {
                    insert_stride
                } else {
                    1
                };
                mf.catch_up_step(pos + 1, pos + used as usize, step);
                if let Some(l) = ldm.as_mut() {
                    l.advance_to(pos + used as usize);
                }
                if let Some(t) = t_catch0 {
                    t_consume_catch += ns(t);
                }
                pos += used as usize;
                if pprof {
                    t_consume_emit += ns(t_consume0.unwrap());
                }
                continue;
            }
            Kind::Rep(k) => {
                if k == 0 {
                    if len_code(len) < 16 {
                        seqs.push(Seq::Rep0Short(len));
                    } else {
                        seqs.push(Seq::Rep0(len));
                    }
                } else {
                    seqs.push(Seq::Rep(k as u8, len));
                    reps.move_to_front(k);
                }
                prev_was_lit = false;
            }
            Kind::Ldm(off) => {
                let n = real_match_len(buf, pos, end, off as usize, len);
                if n >= min_match as u32 {
                    seqs.push(Seq::Ldm(n, off));
                    prev_was_lit = false;
                    prev_off = off;
                } else {
                    seqs.push(Seq::Lit(buf[pos]));
                    prev_was_lit = true;
                }
            }
        }
        let t_catch0 = if pprof {
            Some(std::time::Instant::now())
        } else {
            None
        };
        let step = if len as usize >= LONG_MATCH_STRIDE_MIN {
            insert_stride
        } else {
            1
        };
        mf.catch_up_step(pos + 1, pos + len as usize, step);
        if let Some(l) = ldm.as_mut() {
            l.advance_to(pos + len as usize);
        }
        if let Some(t) = t_catch0 {
            t_consume_catch += ns(t);
        }
        pos += len as usize;
        if pprof {
            t_consume_emit += ns(t_consume0.unwrap());
        }
    }
    if pprof {
        let t_walk = t_walk_ldm + t_walk_chain;
        let t_consume = t_consume_emit + t_consume_catch;
        let t_other =
            t_total.saturating_sub(t_adv + t_rep + t_walk + t_choice + t_lazy + t_consume);
        eprintln!(
            "[parse-profile] iters span={} adv={:.1}ms rep={:.1}ms walk_ldm={:.1}ms walk_chain={:.1}ms choice={:.1}ms lazy={:.1}ms emit={:.1}ms catchup={:.1}ms other={:.1}ms total={:.1}ms",
            end - start,
            t_adv as f64 / 1e6,
            t_rep as f64 / 1e6,
            t_walk_ldm as f64 / 1e6,
            t_walk_chain as f64 / 1e6,
            t_choice as f64 / 1e6,
            t_lazy as f64 / 1e6,
            t_consume_emit as f64 / 1e6,
            t_consume_catch as f64 / 1e6,
            t_other as f64 / 1e6,
            t_total as f64 / 1e6,
        );
    }
    seqs
}

#[inline]
fn real_match_len(buf: &[u8], pos: usize, end: usize, off: usize, want: u32) -> u32 {
    if off == 0 || off > pos {
        return 0;
    }
    let n = (want as usize).min(end.saturating_sub(pos));
    if n == 0 {
        return 0;
    }
    let (a, b) = (pos, pos - off);
    let mut i = 0usize;
    while i + 32 <= n {
        let x0 = read_unaligned(buf, a + i);
        let y0 = read_unaligned(buf, b + i);
        let x1 = read_unaligned(buf, a + i + 8);
        let y1 = read_unaligned(buf, b + i + 8);
        let x2 = read_unaligned(buf, a + i + 16);
        let y2 = read_unaligned(buf, b + i + 16);
        let x3 = read_unaligned(buf, a + i + 24);
        let y3 = read_unaligned(buf, b + i + 24);
        if (x0 ^ y0) | (x1 ^ y1) | (x2 ^ y2) | (x3 ^ y3) != 0 {
            break;
        }
        i += 32;
    }
    while i + 8 <= n {
        let x = read_unaligned(buf, a + i);
        let y = read_unaligned(buf, b + i);
        if x != y {
            return (i + (x ^ y).trailing_zeros() as usize / 8) as u32;
        }
        i += 8;
    }
    while i < n && buf[a + i] == buf[b + i] {
        i += 1;
    }
    i as u32
}

#[inline(always)]
fn read_unaligned(buf: &[u8], at: usize) -> u64 {
    debug_assert!(at + 8 <= buf.len());
    let s: [u8; 8] = buf[at..at + 8].try_into().unwrap();
    u64::from_le_bytes(s)
}

fn push_new_greedy(
    seqs: &mut Vec<Seq>,
    reps: &mut Reps,
    buf: &[u8],
    pos: usize,
    end: usize,
    len: u32,
    off: u32,
    min_match: u32,
) -> u32 {
    debug_assert!(len >= min_match, "caller filters short matches before push");
    debug_assert_eq!(
        real_match_len(buf, pos, end, off as usize, len),
        len,
        "finder-measured length went stale at pos {pos} off {off}"
    );
    if let Some(k) = reps.index_of(off) {
        if k == 0 {
            if len_code(len) < 16 {
                seqs.push(Seq::Rep0Short(len));
            } else {
                seqs.push(Seq::Rep0(len));
            }
        } else {
            seqs.push(Seq::Rep(k as u8, len));
            reps.move_to_front(k);
        }
        return len;
    }
    seqs.push(Seq::New(len, off));
    reps.update(off);
    len
}

fn push_new(
    seqs: &mut Vec<Seq>,
    reps: &mut Reps,
    buf: &[u8],
    pos: usize,
    end: usize,
    len: u32,
    off: u32,
    min_match: u32,
) -> u32 {
    let len = real_match_len(buf, pos, end, off as usize, len);
    if len < min_match {
        seqs.push(Seq::Lit(buf[pos]));
        return 1;
    }
    if let Some(k) = reps.index_of(off) {
        if k == 0 {
            if len_code(len) < 16 {
                seqs.push(Seq::Rep0Short(len));
            } else {
                seqs.push(Seq::Rep0(len));
            }
        } else {
            seqs.push(Seq::Rep(k as u8, len));
            reps.move_to_front(k);
        }
        return len;
    }
    seqs.push(Seq::New(len, off));
    reps.update(off);
    len
}

fn rep_lengths(
    buf: &[u8],
    pos: usize,
    end: usize,
    reps: &Reps,
    min_match: usize,
) -> [u32; REP_COUNT] {
    let mut lens = [0u32; REP_COUNT];
    for (i, &off) in reps.v.iter().enumerate() {
        if off == 0 || off as usize > pos {
            continue;
        }
        let a = pos - off as usize;
        let n = (end - pos).min(MAX_MATCH_LEN as usize);
        // SAFETY: all loads are `read_unaligned` (match starts are arbitrary
        let mut l = 0usize;
        while l + 8 <= n {
            let x = unsafe { buf.as_ptr().add(a + l).cast::<u64>().read_unaligned() };
            let y = unsafe { buf.as_ptr().add(pos + l).cast::<u64>().read_unaligned() };
            if x != y {
                l += (x ^ y).trailing_zeros() as usize / 8;
                break;
            }
            l += 8;
        }
        while l < n && buf[a + l] == buf[pos + l] {
            l += 1;
        }
        if l >= min_match {
            lens[i] = l as u32;
        }
    }
    lens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Lit,
    New(u32, u32),
    Rep(u8, u32, u32),
    Ldm(u32, u32),
}

impl Step {
    #[inline]
    fn len(&self) -> u32 {
        match *self {
            Step::Lit => 1,
            Step::New(l, _) | Step::Rep(_, l, _) | Step::Ldm(l, _) => l,
        }
    }
}

// do not touch. i touched it once. never again
fn parse_optimal_range(
    buf: &[u8],
    start: usize,
    end: usize,
    params: &ParseParams,
    models: &Models,
    use_ldm: bool,
) -> Vec<Seq> {
    if end <= start {
        return Vec::new();
    }
    let min_match = params.mz.min_match as usize;
    let min = params.mz.min_match;
    let mut mf = MatchFinder::new(buf, start, end, params.mz);
    mf.prime_dictionary();
    let mut ldm = if use_ldm && params.ldm.enabled && end > params.mz.window as usize {
        let l = Ldm::new(buf, start, end, params.ldm);
        if l.looks_promising() {
            Some(l)
        } else {
            None
        }
    } else {
        None
    };

    let mut out: Vec<Seq> = Vec::new();
    let mut dp_reps = Reps::new();
    let mut reps = Reps::new();
    let cap = crate::lz::matcher::cand_cap(params.mz.opt_candidates as usize);
    const CAND_SPAN: usize = 1 << 15;
    let mut cand_all = vec![Match { offset: 0, len: 0 }; CAND_SPAN * cap];
    let mut cand_n = vec![0u8; CAND_SPAN];

    let mut block_start = start;
    while block_start < end {
        if crate::stream::cancel_requested() {
            return Vec::new();
        }
        let block_end = (block_start + DP_BLOCK).min(end);
        let m = block_end - block_start;
        const INF: f64 = f64::INFINITY;
        let mut cost = vec![INF; m + 1];
        let mut back: Vec<Option<Step>> = vec![None; m + 1];
        cost[0] = 0.0;

        for i in 0..m {
            if i % CAND_SPAN == 0 {
                let s0 = block_start + i;
                let s1 = (s0 + CAND_SPAN).min(block_end);
                for p in s0..s1 {
                    mf.advance(p);
                }
                let mfr = &mf;
                cand_all[..(s1 - s0) * cap]
                    .par_chunks_mut(cap)
                    .zip(cand_n.par_iter_mut())
                    .enumerate()
                    .with_min_len(1024)
                    .for_each(|(k, (top, n))| *n = mfr.candidates_inserted(s0 + k, top) as u8);
            }
            if cost[i] == INF {
                continue;
            }
            let pos = block_start + i;

            {
                let was_lit = matches!(back[i], Some(Step::Lit));
                let pbyte = if pos > start { buf[pos - 1] } else { 0 };
                let ppbyte = if pos > start + 1 { buf[pos - 2] } else { 0 };
                let ctx = lit_ctx(params.lit_ctx_bits, was_lit, pbyte, ppbyte);
                let c = cost[i]
                    + models.price_lit(ctx, buf[pos])
                    + models.price_flag[flags::LIT as usize];
                if c < cost[i + 1] {
                    cost[i + 1] = c;
                    back[i + 1] = Some(Step::Lit);
                }
            }

            let rl = rep_lengths(buf, pos, end, &dp_reps, min_match);
            for (k, &l) in rl.iter().enumerate() {
                if l == 0 {
                    continue;
                }
                for len in probe_lengths(l).iter() {
                    let j = i + len as usize;
                    if j > m {
                        continue;
                    }
                    let c = cost[i] + models.price_rep(len, k);
                    if c < cost[j] {
                        cost[j] = c;
                        let off = dp_reps.v[k];
                        back[j] = Some(Step::Rep(k as u8, len, off));
                    }
                }
            }

            if let Some(l) = ldm.as_mut() {
                l.advance_to(pos);
            }
            if let Some(hit) = ldm.as_ref().and_then(|l| l.find(pos)) {
                if hit.len as usize >= min_match {
                    for len in probe_lengths(hit.len).iter() {
                        let j = i + len as usize;
                        if j > m {
                            continue;
                        }
                        let c = cost[i] + models.price_ldm(len, hit.offset);
                        if c < cost[j] {
                            cost[j] = c;
                            back[j] = Some(Step::Ldm(len, hit.offset));
                        }
                    }
                }
            }

            let ci = i % CAND_SPAN;
            for cand in cand_all[ci * cap..ci * cap + cand_n[ci] as usize]
                .iter()
                .copied()
            {
                if (cand.len as usize) < min_match {
                    continue;
                }
                let rep_idx = dp_reps.index_of(cand.offset);
                let off_price = if rep_idx.is_none() {
                    models.price_off_at(cand.offset, pos)
                } else {
                    0.0
                };
                for len in probe_lengths(cand.len).iter() {
                    let j = i + len as usize;
                    if j > m {
                        continue;
                    }
                    let pc = if let Some(k) = rep_idx {
                        if false {
                            eprintln!(
                                "    cand off={} len={} REP k={} price={:.2}",
                                cand.offset,
                                len,
                                k,
                                models.price_rep(len, k)
                            );
                        }
                        models.price_rep(len, k)
                    } else {
                        if false {
                            eprintln!(
                                "    cand off={} len={} NEW price={:.2}",
                                cand.offset,
                                len,
                                models.price_new(len, cand.offset)
                            );
                        }
                        models.price_flag[flags::MATCH_NEW as usize]
                            + models.price_len_new(len)
                            + off_price
                    };
                    let c = cost[i] + pc;
                    if c < cost[j] {
                        cost[j] = c;
                        back[j] = Some(if let Some(k) = rep_idx {
                            Step::Rep(k as u8, len, dp_reps.v[k])
                        } else {
                            Step::New(len, cand.offset)
                        });
                    }
                }
            }

            if let Some(step) = back[i + 1] {
                match step {
                    Step::New(_, off) => {
                        if dp_reps.index_of(off).is_none() {
                            dp_reps.update(off);
                        }
                    }
                    Step::Rep(k, _, _) => dp_reps.move_to_front(k as usize),
                    _ => {}
                }
            }
        }

        let mut path: Vec<(usize, Step)> = Vec::new();
        let mut cur = m;
        while cur > 0 {
            match back[cur] {
                Some(step) => {
                    let len = step.len() as usize;
                    path.push((cur - len, step));
                    cur -= len;
                }
                None => {
                    let mut k = cur;
                    while k > 0 {
                        path.push((k - 1, Step::Lit));
                        k -= 1;
                    }
                    cur = 0;
                }
            }
        }
        path.sort_by_key(|(p, _)| *p);

        let mut pos = block_start;

        for (p, step) in path {
            let at = block_start + p;
            if at != pos {
                for i in pos..at {
                    out.push(Seq::Lit(buf[i]));
                }
            }
            match step {
                Step::Lit => {
                    out.push(Seq::Lit(buf[at]));
                    pos = at + 1;
                }
                Step::New(len, off) => {
                    pos = at
                        + push_new(&mut out, &mut reps, buf, at, block_end, len, off, min) as usize;
                }
                Step::Rep(_k, len, off) => {
                    pos = at
                        + push_new(&mut out, &mut reps, buf, at, block_end, len, off, min) as usize;
                }
                Step::Ldm(len, off) => {
                    let n = real_match_len(buf, at, block_end, off as usize, len);
                    if n >= min {
                        out.push(Seq::Ldm(n, off));
                        pos = at + n as usize;
                    } else {
                        out.push(Seq::Lit(buf[at]));
                        pos = at + 1;
                    }
                }
            }
        }
        if pos < block_end {
            for i in pos..block_end {
                out.push(Seq::Lit(buf[i]));
            }
        }
        block_start = block_end;
    }
    out
}

#[derive(Clone, Copy)]
struct Probe {
    lens: [u32; 12],
    n: usize,
}

#[inline]
fn probe_lengths(max_len: u32) -> Probe {
    let mut p = Probe {
        lens: [0; 12],
        n: 0,
    };
    if max_len < 3 {
        return p;
    }
    let push = |v: u32, p: &mut Probe| {
        if p.n < p.lens.len() {
            p.lens[p.n] = v;
            p.n += 1;
        }
    };
    let direct = max_len.min(8);
    for l in 3..=direct {
        push(l, &mut p);
    }
    if max_len > 8 {
        push(max_len, &mut p);
        if max_len >= 10 {
            push(max_len - 1, &mut p);
        }
        let mut probe = 16;
        while probe < max_len {
            push(probe, &mut p);
            probe *= 2;
        }
        if max_len >= 16 {
            push(max_len / 2, &mut p);
        }
        if max_len >= 32 {
            push(max_len / 4, &mut p);
        }
        if max_len >= 64 {
            push(max_len / 8, &mut p);
        }
    }
    let mut w = 0usize;
    for i in 0..p.n {
        let l = p.lens[i];
        if l < 3 || l > max_len {
            continue;
        }
        if w > 0 && p.lens[w - 1] == l {
            continue;
        }
        p.lens[w] = l;
        w += 1;
    }
    for i in 1..w {
        let v = p.lens[i];
        let mut j = i;
        while j > 0 && p.lens[j - 1] > v {
            p.lens[j] = p.lens[j - 1];
            j -= 1;
        }
        p.lens[j] = v;
    }
    p.n = w;
    p
}

impl Probe {
    #[inline]
    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.lens[..self.n].iter().copied()
    }
}

const PROVISIONAL_PREFIX: usize = 64 << 10;

const Q3_MIN_BYTES: usize = 256 << 10;

const Q3_DEFAULT_ITERS: usize = 1;

const MAX_EFFORT_LEVEL: u8 = 9;

const Q3_MAX_ITERS: usize = 8;

const Q3_MIN_GAIN: f64 = 0.003;
const Q3_Q2_GATE: f64 = 0.0004;

const Q3_PATIENCE: usize = 2;

fn uses_optimal(mode: Mode, level: u8) -> bool {
    match mode {
        Mode::Fast => false,
        Mode::Balanced => level >= 4,
        Mode::Neutron | Mode::Hadron | Mode::BytePlane4 => true,
    }
}

fn parse(
    buf: &[u8],
    start: usize,
    params: &ParseParams,
    mode: Mode,
    models: Option<&Models>,
) -> Vec<Seq> {
    match mode {
        Mode::Fast => parse_greedy(buf, start, params, false, None),
        Mode::Balanced if params.level >= 4 => parse_optimal_dispatch(
            buf,
            start,
            params,
            models.expect("DP needs exact price models"),
        ),
        Mode::Balanced => parse_greedy(buf, start, params, true, models),
        Mode::Neutron if params.level == 0 => parse_greedy(buf, start, params, true, models),
        Mode::Neutron | Mode::Hadron | Mode::BytePlane4 => parse_optimal_dispatch(
            buf,
            start,
            params,
            models.expect("DP needs exact price models"),
        ),
    }
}

fn parse_optimal_dispatch(
    buf: &[u8],
    start: usize,
    params: &ParseParams,
    models: &Models,
) -> Vec<Seq> {
    let end = buf.len();
    if end <= start {
        return Vec::new();
    }
    let wins = greedy_windows(end - start, params.threads);
    if wins <= 1 {
        return parse_optimal_range(buf, start, end, params, models, true);
    }
    let mut per = (end - start).div_ceil(wins);
    const ALIGN: usize = 64 << 10;
    per = per.next_multiple_of(ALIGN);
    let mut spans = Vec::with_capacity(wins);
    let mut off = start;
    while off < end {
        let len = per.min(end - off);
        spans.push((off, off + len));
        off += len;
    }
    let span_bounds = spans.clone();
    let mut wp = params.clone();
    wp.ldm = LdmConfig::OFF;
    let mut seqs: Vec<Seq> = spans
        .into_par_iter()
        .map(|(ws, we)| parse_optimal_range(buf, ws, we, &wp, models, false))
        .collect::<Vec<_>>()
        .concat();
    repair_window_reps(&mut seqs, &span_bounds, start);
    seqs
}

struct EncodedStreams {
    bytes: Vec<u8>,
    lit_huffman: bool,
    huff_tables: Vec<u8>,
    lit_adaptive: bool,
    lit_actx_exact: bool,
    lit_mix: bool,
    lit_mix3: bool,
    lit_fse: bool,
    lit_fse_blocks: bool,
    len_ctx: u8,
    len_adapt: bool,
    off_adapt: bool,
    flag_order1: bool,
    flag_models: Vec<u8>,
    ext: u8,
    ext_saved: usize,
    rec: Option<(usize, usize)>,
}

fn encode(
    seqs: &[Seq],
    models: &Models,
    bits: u32,
    buf: &[u8],
    start: usize,
    stats: &mut Stats,
    mode: Mode,
    move_bits: u32,
) -> Result<EncodedStreams> {
    let mut flags: Vec<u8> = Vec::with_capacity(seqs.len());
    let mut lits: Vec<u16> = Vec::with_capacity(seqs.len());
    let mut lit_pred: Vec<i16> = Vec::with_capacity(seqs.len());
    let mut lit_actx: Vec<u16> = Vec::with_capacity(seqs.len());
    let mut lit_c3: Vec<u16> = Vec::with_capacity(seqs.len());
    let mut lit_sp: Vec<[u16; 2]> = Vec::with_capacity(seqs.len());
    let mut lens: Vec<u8> = Vec::with_capacity(seqs.len() / 4 + 8);
    let mut rep_lens: Vec<u8> = Vec::with_capacity(seqs.len() / 4 + 8);
    let mut offs: Vec<u16> = Vec::with_capacity(seqs.len() / 4 + 8);
    let mut len_prev: Vec<u32> = Vec::with_capacity(seqs.len() / 4 + 8);
    let mut rep_prev: Vec<u32> = Vec::with_capacity(seqs.len() / 4 + 8);
    let mut off_len: Vec<u32> = Vec::with_capacity(seqs.len() / 4 + 8);
    let mut low_nibbles: Vec<u8> = Vec::with_capacity(seqs.len() / 4 + 8);
    let mut bit_enc = BitWriter::new();

    let mut prev_was_lit = false;
    let mut prev_off = 1u32;
    let mut prev_len = 0u32;
    let mut reps = Reps::new();
    let mut last_match_off = 0u32;
    let mut has_match = false;
    let mut pos = start;
    for s in seqs {
        match *s {
            Seq::Lit(b) => {
                let b1 = if pos > 0 { buf[pos - 1] } else { 0 };
                let b2 = if pos > 1 { buf[pos - 2] } else { 0 };
                let ctx = lit_ctx(bits, prev_was_lit, b1, b2);
                flags.push(flags::LIT);
                lits.push(pack_ctx(ctx, b as u16));
                let pred = if has_match && (last_match_off as usize) <= pos {
                    buf[pos - last_match_off as usize] as i16
                } else {
                    -1
                };
                lit_pred.push(pred);
                lit_actx.push(((b1 as u16) << 1) | (prev_was_lit as u16));
                lit_c3.push(((b1 as u16) << 4) | ((b2 >> 4) as u16));
                lit_sp.push([1, 2].map(|k| {
                    crate::entropy::litmix::sparse_ctx(k, &buf[..pos], prev_was_lit) as u16
                }));
                prev_was_lit = true;
                has_match = false;
                pos += 1;
            }
            Seq::New(len, off) => {
                flags.push(flags::MATCH_NEW);
                len_prev.push(prev_len);
                off_len.push(len);
                collect_len(&mut lens, &mut bit_enc, len);
                collect_off(&mut offs, &mut low_nibbles, &mut bit_enc, prev_off, off);
                prev_off = off;
                prev_len = len;
                reps.update(off);
                last_match_off = off;
                has_match = true;
                prev_was_lit = false;
                pos += len as usize;
            }
            Seq::Rep0(len) => {
                flags.push(flags::MATCH_REP0);
                rep_prev.push(prev_len);
                collect_len(&mut rep_lens, &mut bit_enc, len);
                prev_len = len;
                last_match_off = reps.v[0];
                has_match = true;
                prev_was_lit = false;
                pos += len as usize;
            }
            Seq::Rep0Short(len) => {
                flags.push(flags::MATCH_REP0_SHORT);
                rep_prev.push(prev_len);
                collect_len(&mut rep_lens, &mut bit_enc, len);
                prev_len = len;
                last_match_off = reps.v[0];
                has_match = true;
                prev_was_lit = false;
                pos += len as usize;
            }
            Seq::Rep(k, len) => {
                flags.push(flags::MATCH_REP1 + (k - 1));
                rep_prev.push(prev_len);
                collect_len(&mut rep_lens, &mut bit_enc, len);
                prev_len = len;
                reps.move_to_front(k as usize);
                last_match_off = reps.v[0];
                has_match = true;
                prev_was_lit = false;
                pos += len as usize;
            }
            Seq::Ldm(len, off) => {
                flags.push(flags::MATCH_LDM);
                len_prev.push(prev_len);
                off_len.push(len);
                collect_len(&mut lens, &mut bit_enc, len);
                collect_off(&mut offs, &mut low_nibbles, &mut bit_enc, prev_off, off);
                prev_off = off;
                prev_len = len;
                last_match_off = off;
                has_match = true;
                prev_was_lit = false;
                pos += len as usize;
            }
        }
    }

    let mut out = Vec::with_capacity(seqs.len() * 2);
    let mut lit_huffman = false;
    let mut huff_tables: Vec<u8> = Vec::new();
    let fse_mode = std::env::var("IMPLODE_LIT_FSE").ok();
    let force_fse = fse_mode.is_some();
    let fse_blocks = fse_mode.as_deref() == Some("blocks");
    let fse_trial = std::env::var_os("IMPLODE_LIT_FSE_TRIAL").is_some() && !force_fse;
    let mut lit_fse = false;
    let mut lit_fse_blocks = false;
    let mut fse_trial_win = false;
    let mut lit_adaptive = false;
    let mut lit_actx_exact = false;
    let mut lit_mix = false;
    let mut lit_mix3 = false;
    let mut lit_mx = false;
    let mut lit_sparse = 0u8;
    let mut len_adapt = false;
    let mut off_adapt = false;
    let mut flag_order1 = false;
    let mut flag_models: Vec<u8> = Vec::new();
    let mut ext = 0u8;
    let mut ext_saved = 0usize;
    let no_ext = NO_EXT.with(|c| c.get());
    let ext_off = no_ext || force_fse || fse_trial;

    let tprof = std::env::var("IMPLODE_PROFILE").is_ok();
    let mut tt = [0u64; 11];
    macro_rules! trial {
        ($slot:expr, $body:block) => {{
            let t0 = if tprof {
                Some(std::time::Instant::now())
            } else {
                None
            };
            let r = $body;
            if let Some(t) = t0 {
                tt[$slot] += t.elapsed().as_nanos() as u64;
            }
            r
        }};
    }

    let flag_syms: Vec<usize> = flags.iter().map(|&f| f as usize).collect();
    if !flag_syms.is_empty() {
        let (rans0, tab0) = trial!(0, {
            let mut enc0 = RansEncoder::default();
            enc0.put_run(&flag_syms, |_| &models.flag);
            let rans0 = enc0.finish()?;
            let mut tab0 = Vec::new();
            models.flag.write(&mut tab0);
            (rans0, tab0)
        });

        let (rans1, tab1) = trial!(1, {
            let mut hists = [[0u32; flags::N]; flags::N];
            let mut ctxs: Vec<usize> = Vec::with_capacity(flags.len());
            {
                let mut prev = 0usize;
                for &f in &flags {
                    hists[prev][f as usize] += 1;
                    ctxs.push(prev);
                    prev = f as usize;
                }
            }
            let models1: Vec<Model> = hists
                .iter()
                .map(|h| Model::from_histogram(flags::N, h))
                .collect();
            let mut enc1 = RansEncoder::default();
            enc1.put_run(&flag_syms, |i| &models1[ctxs[i]]);
            let rans1 = enc1.finish()?;
            let mut tab1 = Vec::new();
            for m in &models1 {
                m.write(&mut tab1);
            }
            (rans1, tab1)
        });

        let mut best: (usize, Vec<u8>, Vec<u8>) = (usize::MAX, Vec::new(), Vec::new());
        if !ext_off {
            let mut hists = vec![[0u32; flags::N]; FlagHist::N_CTX];
            let mut ctxs: Vec<usize> = Vec::with_capacity(flags.len());
            let mut h = FlagHist::default();
            for &f in &flags {
                let c = h.ctx();
                hists[c][f as usize] += 1;
                ctxs.push(c);
                h.push(f);
            }
            let ms: Vec<Model> = hists
                .iter()
                .map(|h| Model::from_histogram(flags::N, h))
                .collect();
            let mut enc = RansEncoder::default();
            enc.put_run(&flag_syms, |i| &ms[ctxs[i]]);
            let r = enc.finish()?;
            let mut t = Vec::new();
            for m in &ms {
                m.write(&mut t);
            }
            best = (r.len() + t.len(), r, t);
        }
        let v24 = (rans1.len() + tab1.len()).min(rans0.len() + tab0.len());
        if best.0 < v24 {
            ext |= EXT_FLAG_CTX;
            ext_saved += v24 - best.0;
            flag_models = best.2;
            stats.stream_flag += put_stream(&mut out, &best.1) as u64;
        } else if rans1.len() + tab1.len() < rans0.len() + tab0.len() {
            flag_order1 = true;
            flag_models = tab1;
            stats.stream_flag += put_stream(&mut out, &rans1) as u64;
        } else {
            stats.stream_flag += put_stream(&mut out, &rans0) as u64;
        }
    } else {
        put_stream(&mut out, &[]);
    }

    if !lits.is_empty() {
        let force_static = std::env::var("IMPLODE_LIT_STATIC").ok();
        let rich_lits = lits.len() >= 8192 && force_static.is_none();
        let (rans_lit, rans_tables) = trial!(2, {
            if rich_lits {
                (Vec::new(), Vec::new())
            } else {
                let lit_syms: Vec<usize> = lits.iter().map(|&v| (v & 0xFF) as usize).collect();
                let mut enc = RansEncoder::default();
                enc.put_run(&lit_syms, |i| &models.lit[ctx_of(lits[i])]);
                let r = enc.finish()?;
                let mut t = Vec::new();
                models.write_lit(&mut t);
                (r, t)
            }
        });

        let huff = trial!(3, {
            if rich_lits {
                (Vec::new(), Vec::new())
            } else {
                let n_ctx = 1usize << bits;
                let mut hists = vec![[0u32; 256]; n_ctx];
                for &v in &lits {
                    hists[ctx_of(v)][(v & 0xFF) as usize] += 1;
                }
                let codecs: Vec<HuffmanCodec> = hists.iter().map(HuffmanCodec::new).collect();
                let mut w = BitWriter::new();
                for &v in &lits {
                    codecs[ctx_of(v)].encode_into(&mut w, (v & 0xFF) as u8)?;
                }
                let lit_bytes = w.finish();
                let mut tables = Vec::new();
                serialize_tables(&codecs, &mut tables);
                (lit_bytes, tables)
            }
        });

        let n_ctx = 1usize << bits;
        let enc_adapt = |which: u8, idx: &[usize]| -> Vec<u8> {
            match which {
                1 => {
                    let mut rc = crate::entropy::rc::RangeEncoder::new();
                    let mut model = crate::entropy::rc::LitModel::new_with_move(n_ctx, move_bits);
                    for &i in idx {
                        let v = lits[i];
                        let matched = if lit_pred[i] >= 0 {
                            Some(lit_pred[i] as u8)
                        } else {
                            None
                        };
                        model.encode(&mut rc, ctx_of(v), (v & 0xFF) as u8, matched);
                    }
                    rc.finish()
                }
                3 => {
                    let mut rc = crate::entropy::rc::RangeEncoder::new();
                    let mut model =
                        crate::entropy::rc::MixedLitModel::new_with_move(n_ctx, 512, move_bits);
                    for &i in idx {
                        let v = lits[i];
                        let matched = if lit_pred[i] >= 0 {
                            Some(lit_pred[i] as u8)
                        } else {
                            None
                        };
                        model.encode(
                            &mut rc,
                            ctx_of(v),
                            lit_actx[i] as usize,
                            (v & 0xFF) as u8,
                            matched,
                        );
                    }
                    rc.finish()
                }
                5..=7 => {
                    let mut rc = crate::entropy::rc::RangeEncoder::new();
                    let kind = which - 5;
                    let c1n = if kind == 0 {
                        n_ctx
                    } else {
                        crate::entropy::litmix::SPARSE_CTXS
                    };
                    let mut model = crate::entropy::litmix::CountLit3::new(c1n, 512, 4096);
                    for &i in idx {
                        let v = lits[i];
                        let c1 = if kind == 0 {
                            ctx_of(v)
                        } else {
                            lit_sp[i][kind as usize - 1] as usize
                        };
                        model.encode(
                            &mut rc,
                            [c1, lit_actx[i] as usize, lit_c3[i] as usize],
                            (v & 0xFF) as u8,
                            (lit_pred[i] >= 0).then_some(lit_pred[i] as u8),
                        );
                    }
                    rc.finish()
                }
                _ => {
                    let mut model = crate::entropy::rc::MixedLitModel3::new_with_move(
                        n_ctx, 512, 4096, move_bits,
                    );
                    model.encode_block(idx.iter().map(|&i| {
                        let v = lits[i];
                        crate::entropy::rc::Lit3 {
                            ctx1: ctx_of(v) as u16,
                            ctx2: lit_actx[i],
                            ctx3: lit_c3[i],
                            byte: (v & 0xFF) as u8,
                            matched: (lit_pred[i] >= 0).then_some(lit_pred[i] as u8),
                        }
                    }))
                }
            }
        };

        if let Some(dir) = std::env::var_os("IMPLODE_DUMP_LITS") {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static N: AtomicUsize = AtomicUsize::new(0);
            let k = N.fetch_add(1, Ordering::Relaxed);
            let mut d = Vec::with_capacity(16 + lits.len() * 9);
            d.extend_from_slice(&(n_ctx as u32).to_le_bytes());
            d.extend_from_slice(&move_bits.to_le_bytes());
            d.extend_from_slice(&(lits.len() as u64).to_le_bytes());
            for i in 0..lits.len() {
                d.extend_from_slice(&(ctx_of(lits[i]) as u16).to_le_bytes());
                d.extend_from_slice(&lit_actx[i].to_le_bytes());
                d.extend_from_slice(&lit_c3[i].to_le_bytes());
                d.push((lits[i] & 0xFF) as u8);
                d.extend_from_slice(&lit_pred[i].to_le_bytes());
            }
            let _ = std::fs::write(std::path::Path::new(&dir).join(format!("lits{k}.bin")), d);
        }
        let full_idx: Vec<usize> = (0..lits.len()).collect();
        let pick_count = |idx: &[usize]| -> u8 {
            let sample = &idx[..idx.len().min(1 << 16)];
            (5..=7u8)
                .map(|w| (enc_adapt(w, sample).len(), w))
                .min()
                .map_or(5, |(_, w)| w)
        };
        let adaptive_lit: Vec<u8>;
        let mut winner: u8;
        if rich_lits {
            let forced_adapt = std::env::var("IMPLODE_LIT_ADAPT").ok();
            if let Some(f) = forced_adapt {
                winner = match f.as_str() {
                    "class" => 1,
                    "mix" => 3,
                    _ => 4,
                };
                adaptive_lit = trial!(4 + winner as usize, { enc_adapt(winner, &full_idx) });
            } else {
                match mode {
                    Mode::Balanced | Mode::Neutron | Mode::Hadron
                        if buf.len() - start <= (1 << 20) =>
                    {
                        let a1 = trial!(4, { enc_adapt(1, &full_idx) });
                        let a3 = trial!(5, { enc_adapt(3, &full_idx) });
                        let w3 = if matches!(mode, Mode::Neutron | Mode::Hadron) && !no_ext {
                            pick_count(&full_idx)
                        } else {
                            4
                        };
                        let a4 = trial!(6, { enc_adapt(w3, &full_idx) });
                        let mut best = a1;
                        winner = 1;
                        if a3.len() < best.len() {
                            best = a3;
                            winner = 3;
                        }
                        if a4.len() < best.len() {
                            best = a4;
                            winner = w3;
                        }
                        adaptive_lit = best;
                    }
                    Mode::Neutron if !no_ext => {
                        winner = pick_count(&full_idx);
                        adaptive_lit = trial!(6, { enc_adapt(winner, &full_idx) });
                    }
                    Mode::Fast | Mode::Balanced | Mode::Neutron => {
                        adaptive_lit = trial!(6, { enc_adapt(4, &full_idx) });
                        winner = 4;
                    }
                    _ => {
                        let a1 = trial!(4, { enc_adapt(1, &full_idx) });
                        let a3 = trial!(5, { enc_adapt(3, &full_idx) });
                        let a4 = trial!(6, { enc_adapt(4, &full_idx) });
                        let mut best = a1;
                        winner = 1;
                        if a3.len() < best.len() {
                            best = a3;
                            winner = 3;
                        }
                        if a4.len() < best.len() {
                            best = a4;
                            winner = 4;
                        }
                        adaptive_lit = best;
                    }
                }
            }
        } else {
            adaptive_lit = trial!(4, { enc_adapt(1, &full_idx) });
            winner = 1;
        }
        let exact_ctx = false;
        let mix = winner == 3;
        let mix3 = winner == 4;
        lit_actx_exact = exact_ctx;
        lit_mix = mix;
        lit_mix3 = mix3;
        lit_mx = (5..=7).contains(&winner);
        lit_sparse = if lit_mx { winner - 5 } else { 0 };

        let mut nctx_bytes = Vec::new();
        put_varint(&mut nctx_bytes, (1usize << bits) as u64);
        let mut fse_lit: Vec<u8> = Vec::new();
        let mut fse_total = usize::MAX;
        if (force_fse || fse_trial) && !lits.is_empty() {
            let syms: Vec<u8> = lits.iter().map(|&v| v as u8).collect();
            if fse_blocks && force_fse {
                let ctxs: Vec<u8> = lits.iter().map(|&v| ctx_of(v) as u8).collect();
                let classes = std::env::var("IMPLODE_FSE_CLASSES")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(4)
                    .clamp(1, 16);
                let block = std::env::var("IMPLODE_FSE_BLOCK")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(256 << 10)
                    .max(4096);
                fse_lit = crate::entropy::fse::encode_blocks(&syms, &ctxs, classes, block);
                fse_total = fse_lit.len() + nctx_bytes.len();
            } else {
                let tables: Vec<crate::entropy::fse::FseTable> = models
                    .lit
                    .iter()
                    .map(|m| crate::entropy::fse::FseTable::new(m, 12))
                    .collect();
                fse_lit = crate::entropy::fse::encode(&syms, |i| &tables[ctx_of(lits[i])]);
                let mut t = Vec::new();
                models.write_lit(&mut t);
                fse_total = fse_lit.len() + t.len() + nctx_bytes.len();
            }
        }
        let rans_total = if rich_lits {
            usize::MAX
        } else {
            rans_lit.len() + rans_tables.len()
        };
        let huff_total = if rich_lits {
            usize::MAX
        } else {
            huff.0.len() + huff.1.len() + nctx_bytes.len()
        };
        let adapt_total = adaptive_lit.len() + nctx_bytes.len();
        fse_trial_win = fse_trial && fse_total < adapt_total;
        if (force_fse || fse_trial_win) && !fse_lit.is_empty() {
            lit_fse = true;
            lit_fse_blocks = force_fse && fse_blocks;
            lit_adaptive = false;
            lit_huffman = false;
            lit_mix = false;
            lit_mix3 = false;
            lit_mx = false;
            lit_actx_exact = false;
            stats.stream_lit += put_stream(&mut out, &fse_lit) as u64;
        } else if force_static.as_deref() == Some("huff") && !huff.0.is_empty() {
            lit_huffman = true;
            huff_tables = huff.1;
            stats.stream_lit += put_stream(&mut out, &huff.0) as u64;
        } else if force_static.as_deref() == Some("rans") && !rans_lit.is_empty() {
            stats.stream_lit += put_stream(&mut out, &rans_lit) as u64;
        } else if adapt_total < rans_total && adapt_total < huff_total {
            lit_adaptive = true;
            stats.stream_lit += put_stream(&mut out, &adaptive_lit) as u64;
        } else if huff_total < rans_total {
            lit_huffman = true;
            huff_tables = huff.1;
            stats.stream_lit += put_stream(&mut out, &huff.0) as u64;
        } else {
            stats.stream_lit += put_stream(&mut out, &rans_lit) as u64;
        }
    } else {
        put_stream(&mut out, &[]);
    }

    let len_syms: Vec<usize> = lens.iter().map(|&c| c as usize).collect();
    let rep_syms: Vec<usize> = rep_lens.iter().map(|&c| c as usize).collect();
    let (rans_len, rans_rep) = trial!(7, {
        let rans_len = if !len_syms.is_empty() {
            let mut enc = RansEncoder::default();
            enc.put_run(&len_syms, |_| &models.len_new);
            enc.finish()?
        } else {
            Vec::new()
        };
        let rans_rep = if !rep_syms.is_empty() {
            let mut enc = RansEncoder::default();
            enc.put_run(&rep_syms, |_| &models.len_rep);
            enc.finish()?
        } else {
            Vec::new()
        };
        (rans_len, rans_rep)
    });
    let mut len_tables = 0usize;
    if !len_syms.is_empty() {
        let mut t = Vec::new();
        models.len_new.write(&mut t);
        len_tables += t.len();
    }
    if !rep_syms.is_empty() {
        let mut t = Vec::new();
        models.len_rep.write(&mut t);
        len_tables += t.len();
    }
    let mut len_variants = [
        trial!(8, {
            encode_adapt_lengths(&len_syms, &len_prev, &rep_syms, &rep_prev, 0, move_bits)?
        }),
        trial!(8, {
            encode_adapt_lengths(&len_syms, &len_prev, &rep_syms, &rep_prev, 1, move_bits)?
        }),
        trial!(8, {
            encode_adapt_lengths(&len_syms, &len_prev, &rep_syms, &rep_prev, 2, move_bits)?
        }),
    ];

    let off_syms: Vec<usize> = offs.iter().map(|&v| (v & 0xFF) as usize).collect();
    let rans_off = trial!(9, {
        if !off_syms.is_empty() {
            let mut enc = RansEncoder::default();
            enc.put_run(&off_syms, |i| &models.off[ctx_of(offs[i])]);
            enc.finish()?
        } else {
            Vec::new()
        }
    });
    let mut off_tables = 0usize;
    if !off_syms.is_empty() {
        for m in &models.off {
            let mut t = Vec::new();
            m.write(&mut t);
            off_tables += t.len();
        }
    }
    let mut off_variants = [
        trial!(10, { encode_adapt_offs(&offs, &off_len, 0, move_bits)? }),
        trial!(10, { encode_adapt_offs(&offs, &off_len, 1, move_bits)? }),
        trial!(10, { encode_adapt_offs(&offs, &off_len, 2, move_bits)? }),
    ];

    let rec = if matches!(mode, Mode::Neutron | Mode::Hadron) && !ext_off && !off_syms.is_empty() {
        record_stride(&buf[start..])
    } else {
        None
    };
    let mut rec_out: Vec<u8> = Vec::new();
    let mut rec_class: Option<usize> = None;
    let rec = rec.and_then(|r| {
        let (offs_r, bits_r, rec_bytes) = rec_streams(seqs, start, r, move_bits);
        let var_r = [0u8, 1, 2].map(|k| encode_adapt_offs(&offs_r, &off_len, k, move_bits));
        let extra = |o: &[u16]| {
            o.iter()
                .map(|&v| off_extra_bits((v & 0xFF) as usize) as usize)
                .sum::<usize>()
                / 8
        };
        let low_plain = {
            let lows: Vec<usize> = low_nibbles.iter().map(|&n| n as usize).collect();
            let mut enc = RansEncoder::default();
            enc.put_run(&lows, |_| &models.off_low);
            enc.finish().ok()?.len()
        };
        let lens = |i: usize| len_variants[i].0.len() + len_variants[i].1.len();
        let plain = (0..3)
            .map(|i| lens(i) + off_variants[i].len())
            .min()?
            .min(lens(0) + rans_off.len() + off_tables)
            + low_plain
            + extra(&offs);
        let (i_r, with) = (0..3)
            .map(|i| {
                (
                    i,
                    lens(i) + var_r[i].as_ref().map_or(usize::MAX / 2, |v| v.len()),
                )
            })
            .min_by_key(|x| x.1)?;
        if with + rec_bytes.len() + extra(&offs_r) + 6 >= plain {
            return None;
        }
        ext_saved += plain - (with + rec_bytes.len() + extra(&offs_r));
        offs = offs_r;
        bit_enc = bits_r;
        low_nibbles.clear();
        rec_out = rec_bytes;
        for (i, v) in var_r.into_iter().enumerate() {
            off_variants[i] = if i == i_r { v.ok()? } else { Vec::new() };
        }
        rec_class = Some(i_r);
        Some(r)
    });
    let mut best = 0usize;
    let mut best_total = usize::MAX;
    for i in 0..3 {
        if rec_class.is_some_and(|c| c != i) {
            continue;
        }
        let total = len_variants[i].0.len() + len_variants[i].1.len() + off_variants[i].len();
        if total < best_total {
            best_total = total;
            best = i;
        }
    }
    if force_fse || fse_trial_win {
        best = 0;
    }
    let use_len_ctx = best as u8;
    let (adapt_len, adapt_rep) = std::mem::take(&mut len_variants[best]);
    let adapt_off = std::mem::take(&mut off_variants[best]);

    let rans_total = rans_len.len() + rans_rep.len() + len_tables;
    let adapt_total = adapt_len.len() + adapt_rep.len();
    let rep_out = if !(len_syms.is_empty() && rep_syms.is_empty()) && adapt_total < rans_total {
        len_adapt = true;
        stats.stream_len += put_stream(&mut out, &adapt_len) as u64;
        adapt_rep
    } else {
        stats.stream_len += put_stream(&mut out, &rans_len) as u64;
        rans_rep
    };
    if !off_syms.is_empty() && (rec.is_some() || adapt_off.len() < rans_off.len() + off_tables) {
        off_adapt = true;
        stats.stream_off += put_stream(&mut out, &adapt_off) as u64;
    } else {
        stats.stream_off += put_stream(&mut out, &rans_off) as u64;
    }

    stats.stream_rep += put_stream(&mut out, &rep_out) as u64;

    let low_out = if low_nibbles.is_empty() {
        Vec::new()
    } else {
        let lows: Vec<usize> = low_nibbles.iter().map(|&n| n as usize).collect();
        let mut enc = RansEncoder::default();
        enc.put_run(&lows, |_| &models.off_low);
        enc.finish()?
    };
    stats.stream_low += put_stream(&mut out, &low_out) as u64;

    stats.stream_bits += put_stream(&mut out, &bit_enc.finish()) as u64;
    if rec.is_some() {
        stats.stream_off += put_stream(&mut out, &rec_out) as u64;
    }
    if tprof {
        eprintln!(
            "[trial-profile] flag0={:.1}ms flag1={:.1}ms lit_rans={:.1}ms lit_huff={:.1}ms lit_class={:.1}ms lit_mix={:.1}ms lit_mix3={:.1}ms len_rans={:.1}ms len_adapt={:.1}ms off_rans={:.1}ms off_adapt={:.1}ms",
            tt[0] as f64 / 1e6,
            tt[1] as f64 / 1e6,
            tt[2] as f64 / 1e6,
            tt[3] as f64 / 1e6,
            tt[4] as f64 / 1e6,
            tt[5] as f64 / 1e6,
            tt[6] as f64 / 1e6,
            tt[7] as f64 / 1e6,
            tt[8] as f64 / 1e6,
            tt[9] as f64 / 1e6,
            tt[10] as f64 / 1e6,
        );
    }
    Ok(EncodedStreams {
        bytes: out,
        lit_huffman,
        huff_tables,
        lit_adaptive,
        lit_actx_exact,
        lit_mix,
        lit_mix3,
        lit_fse,
        lit_fse_blocks,
        len_ctx: use_len_ctx,
        len_adapt,
        off_adapt,
        flag_order1,
        flag_models,
        ext: ext
            | if lit_mx && lit_adaptive {
                EXT_LITMIX | (lit_sparse << EXT_SPARSE_SHIFT)
            } else {
                0
            }
            | if rec.is_some() { EXT_REC } else { 0 },
        ext_saved,
        rec,
    })
}

#[inline]
fn pack_ctx(ctx: usize, sym: u16) -> u16 {
    debug_assert!(
        ctx <= 0xFF,
        "literal context index {ctx} does not fit in a u16's high byte"
    );
    ((ctx as u16) << 8) | (sym & 0xFF)
}

#[inline]
fn ctx_of(packed: u16) -> usize {
    (packed >> 8) as usize
}

#[inline]
fn collect_len(lens: &mut Vec<u8>, bits: &mut BitWriter, len: u32) {
    let c = len_code(len);
    debug_assert!(c < LEN_ALPHABET);
    lens.push(c as u8);
    let eb = len_extra_bits(c);
    if eb > 0 {
        bits.put(len - len_base(c), eb);
    }
}

#[inline]
fn collect_off(
    offs: &mut Vec<u16>,
    low_nibbles: &mut Vec<u8>,
    bits: &mut BitWriter,
    prev_off: u32,
    off: u32,
) {
    let (code, low, extra) = off_encode(off);
    debug_assert!(
        code < OFF_ALPHABET,
        "offset code {code} exceeds the alphabet"
    );
    offs.push(pack_ctx(off_ctx(prev_off), code as u16));
    low_nibbles.push(low as u8);
    let eb = off_extra_bits(code);
    if eb > 0 {
        bits.put(extra, eb);
    }
}

fn rec_streams(
    seqs: &[Seq],
    start: usize,
    (stride, phase): (usize, usize),
    move_bits: u32,
) -> (Vec<u16>, BitWriter, Vec<u8>) {
    let (mut offs, mut lows, mut lens) = (Vec::new(), Vec::new(), Vec::new());
    let mut bits = BitWriter::new();
    let mut rc = crate::entropy::rc::RangeEncoder::new();
    let mut m =
        crate::entropy::rc::BitTreeModel::new_with_move(REC_CTXS, rec_bits(stride), move_bits);
    let (mut pos, mut prev) = (start, 1u32);
    for s in seqs {
        match *s {
            Seq::Lit(_) => pos += 1,
            Seq::New(len, off) | Seq::Ldm(len, off) => {
                collect_len(&mut lens, &mut bits, len);
                let (q, d) = (off as usize / stride, off as usize % stride);
                m.encode(
                    &mut rc,
                    rec_ctx((pos - start + phase) % stride, stride, q),
                    d,
                );
                let v = (q as u32 + 1) << 4;
                collect_off(&mut offs, &mut lows, &mut bits, prev, v);
                prev = v;
                pos += len as usize;
            }
            Seq::Rep0(len) | Seq::Rep0Short(len) | Seq::Rep(_, len) => {
                collect_len(&mut lens, &mut bits, len);
                pos += len as usize;
            }
        }
    }
    (offs, bits, rc.finish())
}

fn put_stream(out: &mut Vec<u8>, bytes: &[u8]) -> usize {
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
    bytes.len()
}

#[inline]
fn len_ctx_class(x: u32, classes: u8) -> usize {
    match classes {
        0 => 0,
        1 => usize::from(x >= LEN_CTX_THRESHOLD),
        _ => {
            if x < 8 {
                0
            } else if x < 32 {
                1
            } else {
                2
            }
        }
    }
}

fn encode_adapt_lengths(
    len_syms: &[usize],
    len_prev: &[u32],
    rep_syms: &[usize],
    rep_prev: &[u32],
    classes: u8,
    move_bits: u32,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let rows = classes as usize + 1;
    let mut rc = crate::entropy::rc::RangeEncoder::new();
    let mut m = crate::entropy::rc::BitTreeModel::new_with_move(rows, 7, move_bits);
    for (i, &s) in len_syms.iter().enumerate() {
        m.encode(&mut rc, len_ctx_class(len_prev[i], classes), s);
    }
    let a = rc.finish();
    let mut rc2 = crate::entropy::rc::RangeEncoder::new();
    let mut m2 = crate::entropy::rc::BitTreeModel::new_with_move(rows, 7, move_bits);
    for (i, &s) in rep_syms.iter().enumerate() {
        m2.encode(&mut rc2, len_ctx_class(rep_prev[i], classes), s);
    }
    Ok((a, rc2.finish()))
}

fn encode_adapt_offs(
    offs: &[u16],
    off_len: &[u32],
    classes: u8,
    move_bits: u32,
) -> Result<Vec<u8>> {
    let mut rc = crate::entropy::rc::RangeEncoder::new();
    let mut m = crate::entropy::rc::BitTreeModel::new_with_move(
        OFF_CTX_ROWS * (classes as usize + 1),
        8,
        move_bits,
    );
    for (i, &v) in offs.iter().enumerate() {
        let ctx = ctx_of(v) + OFF_CTX_ROWS * len_ctx_class(off_len[i], classes);
        m.encode(&mut rc, ctx, (v & 0xFF) as usize);
    }
    Ok(rc.finish())
}

fn assemble(
    streams: &EncodedStreams,
    models: &Models,
    params: &ParseParams,
    n_seq: usize,
    orig_len: usize,
    dict_len: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(streams.bytes.len() + 512);
    out.push(if streams.lit_fse_blocks {
        Backend::FseBlocks as u8
    } else if streams.lit_fse {
        Backend::Fse as u8
    } else {
        Backend::Rans as u8
    });
    let version = if streams.lit_fse_blocks {
        CHUNK_VERSION_FSE_BLOCKS
    } else if streams.lit_fse {
        CHUNK_VERSION_FSE
    } else if streams.ext != 0 {
        CHUNK_VERSION_EXT
    } else {
        CHUNK_VERSION_MOVE4 + streams.len_ctx
    };
    out.push(version);
    if version >= CHUNK_VERSION_MODES {
        let modes = (if streams.lit_huffman {
            MODE_LIT_HUFF
        } else {
            0
        }) | (if streams.flag_order1 {
            MODE_FLAG_ORDER1
        } else {
            0
        }) | (if streams.lit_adaptive {
            MODE_LIT_ADAPT
        } else {
            0
        }) | (if streams.lit_actx_exact {
            MODE_LIT_ACTX
        } else {
            0
        }) | (if streams.lit_mix { MODE_LIT_MIX } else { 0 })
            | (if streams.lit_mix3 { MODE_LIT_MIX3 } else { 0 })
            | (if streams.len_adapt { MODE_LEN_ADAPT } else { 0 })
            | (if streams.off_adapt { MODE_OFF_ADAPT } else { 0 });
        out.push(modes);
    }
    if version == CHUNK_VERSION_EXT {
        out.push(streams.ext | streams.len_ctx);
        if let Some((stride, phase)) = streams.rec {
            put_varint(&mut out, stride as u64);
            put_varint(&mut out, phase as u64);
        }
    }
    put_varint(&mut out, orig_len as u64);
    put_varint(&mut out, params.ldm.enabled as u64);
    put_varint(
        &mut out,
        (params.mz.min_match as u64) | ((REP_COUNT as u64) << 8),
    );
    put_varint(&mut out, params.lit_ctx_bits as u64);
    put_varint(&mut out, n_seq as u64);
    put_varint(&mut out, dict_len as u64);
    write_filter_header(&params.filter, &mut out);
    if version >= CHUNK_VERSION_MODES {
        put_varint(&mut out, models.n_ctx as u64);
        if streams.lit_adaptive {
        } else if streams.lit_huffman {
            out.extend_from_slice(&streams.huff_tables);
        } else if streams.lit_fse_blocks {
        } else {
            for m in &models.lit {
                m.write(&mut out);
            }
        }
        if streams.flag_order1 || streams.ext & EXT_FLAG_CTX != 0 {
            out.extend_from_slice(&streams.flag_models);
        } else {
            models.flag.write(&mut out);
        }
        if !streams.len_adapt {
            models.len_new.write(&mut out);
            models.len_rep.write(&mut out);
        }
        if !streams.off_adapt {
            for m in &models.off {
                m.write(&mut out);
            }
        }
        models.off_low.write(&mut out);
    } else if streams.lit_huffman {
        put_varint(&mut out, models.n_ctx as u64);
        out.extend_from_slice(&streams.huff_tables);
        models.write_tail(&mut out);
    } else {
        models.write(&mut out);
    }
    out.extend_from_slice(&streams.bytes);
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SeqMeta {
    flag: u8,
    len: u32,
    off: u32,
}

struct RecDec<'a> {
    stride: usize,
    phase: usize,
    pos: usize,
    model: crate::entropy::rc::BitTreeModel,
    rc: crate::entropy::rc::RangeDecoder<'a>,
}

impl RecDec<'_> {
    fn offset(&mut self, v: u32) -> Result<u32> {
        let q = (v >> 4) as usize - 1;
        let col = (self.pos.wrapping_add(self.phase)) % self.stride;
        let d = self
            .model
            .decode(&mut self.rc, rec_ctx(col, self.stride, q));
        let off = (q as u64) * self.stride as u64 + d as u64;
        if d >= self.stride || off == 0 || off > u32::MAX as u64 {
            return Err(Error::CorruptStream("bad record offset".into()));
        }
        Ok(off as u32)
    }
}

struct MetaState<'a> {
    rec: Option<RecDec<'a>>,
    is_v2: bool,
    is_v3: bool,
    is_v7: bool,
    len_ctx_classes: u8,
    len_adapt: bool,
    off_adapt: bool,
    len_new_model: Model,
    len_rep_model: Model,
    off_models: Vec<Model>,
    off_low: Model,
    is_low: bool,
    low_dec: Option<RansDecoder<'a>>,
    len_dec: Option<RansDecoder<'a>>,
    off_dec: Option<RansDecoder<'a>>,
    rep_dec: Option<RansDecoder<'a>>,
    bit: BitReader<'a>,
    len_am: Option<crate::entropy::rc::BitTreeModel>,
    len_rc: Option<crate::entropy::rc::RangeDecoder<'a>>,
    rep_am: Option<crate::entropy::rc::BitTreeModel>,
    rep_rc: Option<crate::entropy::rc::RangeDecoder<'a>>,
    off_am: Option<crate::entropy::rc::BitTreeModel>,
    off_rc: Option<crate::entropy::rc::RangeDecoder<'a>>,
    reps: Reps,
    prev_off: u32,
    prev_len: u32,
}

impl<'a> MetaState<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        is_v2: bool,
        is_v3: bool,
        is_v7: bool,
        len_ctx_classes: u8,
        len_adapt: bool,
        off_adapt: bool,
        n_len: usize,
        n_off: usize,
        n_rep: usize,
        len_new_model: Model,
        len_rep_model: Model,
        off_models: Vec<Model>,
        off_low: Model,
        is_low: bool,
        len_bytes: &'a [u8],
        off_bytes: &'a [u8],
        rep_bytes: &'a [u8],
        low_bytes: &'a [u8],
        bit_bytes: &'a [u8],
        move_bits: u32,
        rec: Option<(usize, usize)>,
        rec_bytes: &'a [u8],
    ) -> Result<Self> {
        if rec.is_some() && n_off > 0 && !off_adapt {
            return Err(Error::CorruptStream(
                "record offsets need adaptive offsets".into(),
            ));
        }
        let is_low = is_low && rec.is_none();
        let len_dec = if !len_adapt && n_len > 0 {
            Some(RansDecoder::new(len_bytes)?)
        } else {
            if !len_adapt && !len_bytes.is_empty() {
                return Err(Error::CorruptStream(
                    "unexpected length stream bytes".into(),
                ));
            }
            None
        };
        let off_dec = if !off_adapt && n_off > 0 {
            Some(RansDecoder::new(off_bytes)?)
        } else {
            if !off_adapt && !off_bytes.is_empty() {
                return Err(Error::CorruptStream(
                    "unexpected offset stream bytes".into(),
                ));
            }
            None
        };
        let rep_dec = if !len_adapt && n_rep > 0 {
            Some(RansDecoder::new(rep_bytes)?)
        } else {
            if !len_adapt && !rep_bytes.is_empty() {
                return Err(Error::CorruptStream(
                    "unexpected repeat-length stream bytes".into(),
                ));
            }
            None
        };
        Ok(MetaState {
            rec: rec.map(|(stride, phase)| RecDec {
                stride,
                phase,
                pos: 0,
                model: crate::entropy::rc::BitTreeModel::new_with_move(
                    REC_CTXS,
                    rec_bits(stride),
                    move_bits,
                ),
                rc: crate::entropy::rc::RangeDecoder::new(rec_bytes),
            }),
            is_v2,
            is_v3,
            is_v7,
            len_ctx_classes,
            len_adapt,
            off_adapt,
            len_new_model,
            len_rep_model,
            off_models,
            off_low,
            is_low,
            low_dec: if is_low && !low_bytes.is_empty() {
                Some(RansDecoder::new(low_bytes)?)
            } else {
                if is_low && n_off > 0 {
                    return Err(Error::CorruptStream("missing low-nibble stream".into()));
                }
                None
            },
            len_dec,
            off_dec,
            rep_dec,
            bit: BitReader::new(bit_bytes),
            len_am: if len_adapt {
                Some(crate::entropy::rc::BitTreeModel::new_with_move(
                    len_ctx_classes as usize + 1,
                    7,
                    move_bits,
                ))
            } else {
                None
            },
            len_rc: if len_adapt {
                Some(crate::entropy::rc::RangeDecoder::new(len_bytes))
            } else {
                None
            },
            rep_am: if len_adapt {
                Some(crate::entropy::rc::BitTreeModel::new_with_move(
                    len_ctx_classes as usize + 1,
                    7,
                    move_bits,
                ))
            } else {
                None
            },
            rep_rc: if len_adapt {
                Some(crate::entropy::rc::RangeDecoder::new(rep_bytes))
            } else {
                None
            },
            off_am: if off_adapt {
                Some(crate::entropy::rc::BitTreeModel::new_with_move(
                    OFF_CTX_ROWS * (len_ctx_classes as usize + 1),
                    8,
                    move_bits,
                ))
            } else {
                None
            },
            off_rc: if off_adapt {
                Some(crate::entropy::rc::RangeDecoder::new(off_bytes))
            } else {
                None
            },
            reps: Reps::new(),
            prev_off: 1,
            prev_len: 0,
        })
    }

    #[inline]
    fn len_ctx(&self) -> usize {
        len_ctx_class(self.prev_len, self.len_ctx_classes)
    }

    #[inline]
    fn off_ctx_for(&self, len: u32) -> usize {
        off_ctx(self.prev_off) + OFF_CTX_ROWS * len_ctx_class(len, self.len_ctx_classes)
    }

    #[inline]
    fn next(&mut self, f: u8) -> Result<SeqMeta> {
        let m = self.next_seq(f)?;
        if let Some(r) = self.rec.as_mut() {
            r.pos = r
                .pos
                .wrapping_add(if f == flags::LIT { 1 } else { m.len as usize });
        }
        Ok(m)
    }

    fn next_seq(&mut self, f: u8) -> Result<SeqMeta> {
        match f {
            flags::LIT => Ok(SeqMeta {
                flag: f,
                len: 0,
                off: 0,
            }),
            flags::MATCH_NEW | flags::MATCH_LDM => {
                let lctx = self.len_ctx();
                let len = get_len(
                    self.len_adapt,
                    &mut self.len_am,
                    &mut self.len_rc,
                    &mut self.len_dec,
                    &mut self.bit,
                    &self.len_new_model,
                    self.is_v3,
                    self.is_v7,
                    lctx,
                )?;
                self.prev_len = len;
                let octx = self.off_ctx_for(len);
                let ocode = get_off_code(
                    self.off_adapt,
                    &mut self.off_am,
                    &mut self.off_rc,
                    &mut self.off_dec,
                    &self.off_models,
                    octx,
                )?;
                let low = if self.rec.is_some() {
                    0
                } else if self.is_low {
                    self.low_dec
                        .as_mut()
                        .ok_or_else(|| Error::CorruptStream("low-nibble stream exhausted".into()))?
                        .decode(&self.off_low)? as u32
                } else {
                    self.bit.get(OFF_LOW_BITS)?
                };
                let eb = off_extra_bits(ocode);
                let extra = if eb > 0 { self.bit.get(eb)? } else { 0 };
                let off = off_decode(ocode, low, extra)?;
                self.prev_off = off;
                let off = match self.rec.as_mut() {
                    Some(r) => r.offset(off)?,
                    None => off,
                };
                if f == flags::MATCH_NEW {
                    self.reps.update(off);
                }
                Ok(SeqMeta { flag: f, len, off })
            }
            flags::MATCH_REP0 | flags::MATCH_REP0_SHORT => {
                let lctx = self.len_ctx();
                let len = if self.is_v2 {
                    get_len(
                        self.len_adapt,
                        &mut self.rep_am,
                        &mut self.rep_rc,
                        &mut self.rep_dec,
                        &mut self.bit,
                        &self.len_rep_model,
                        self.is_v3,
                        self.is_v7,
                        lctx,
                    )?
                } else {
                    get_len(
                        self.len_adapt,
                        &mut self.len_am,
                        &mut self.len_rc,
                        &mut self.len_dec,
                        &mut self.bit,
                        &self.len_new_model,
                        self.is_v3,
                        self.is_v7,
                        lctx,
                    )?
                };
                self.prev_len = len;
                Ok(SeqMeta {
                    flag: f,
                    len,
                    off: self.reps.v[0],
                })
            }
            flags::MATCH_REP1 | flags::MATCH_REP2 | flags::MATCH_REP3 => {
                let k = (f - flags::MATCH_REP1 + 1) as usize;
                debug_assert!((1..REP_COUNT).contains(&k));
                let lctx = self.len_ctx();
                let len = if self.is_v2 {
                    get_len(
                        self.len_adapt,
                        &mut self.rep_am,
                        &mut self.rep_rc,
                        &mut self.rep_dec,
                        &mut self.bit,
                        &self.len_rep_model,
                        self.is_v3,
                        self.is_v7,
                        lctx,
                    )?
                } else {
                    get_len(
                        self.len_adapt,
                        &mut self.len_am,
                        &mut self.len_rc,
                        &mut self.len_dec,
                        &mut self.bit,
                        &self.len_new_model,
                        self.is_v3,
                        self.is_v7,
                        lctx,
                    )?
                };
                self.prev_len = len;
                self.reps.move_to_front(k);
                Ok(SeqMeta {
                    flag: f,
                    len,
                    off: self.reps.v[0],
                })
            }
            _ => Err(Error::CorruptStream(
                "unknown sequence flag in stream".into(),
            )),
        }
    }

    fn expect_end(&self) -> Result<()> {
        if let Some(d) = self.len_dec.as_ref() {
            d.expect_end()?;
        }
        if let Some(d) = self.off_dec.as_ref() {
            d.expect_end()?;
        }
        if let Some(d) = self.rep_dec.as_ref() {
            d.expect_end()?;
        }
        if let Some(d) = self.low_dec.as_ref() {
            d.expect_end()?;
        }
        Ok(())
    }

    fn finish(&self) -> Result<()> {
        self.expect_end()?;
        Ok(())
    }
}

const META_BATCH: usize = 32768;

fn fill_meta(
    ms: &mut MetaState<'_>,
    flags: &mut std::vec::IntoIter<u8>,
    batch: &mut Vec<SeqMeta>,
) -> Result<bool> {
    batch.clear();
    for f in flags.by_ref() {
        batch.push(ms.next(f)?);
        if batch.len() == META_BATCH {
            return Ok(true);
        }
    }
    Ok(!batch.is_empty())
}

const META_QUEUE: usize = 4;

struct Consumer<'a> {
    out: Vec<u8>,
    floor: usize,
    version: u8,
    bits: u32,
    max_out: usize,
    lit_matched_ok: bool,
    lit_actx_exact: bool,
    lit_mix: bool,
    lit_mix3: bool,
    lit_huffman: bool,
    lit_fse: bool,
    lit_fse_blocks: bool,
    lit_adaptive: bool,
    lit_dec: Option<RansDecoder<'a>>,
    lit_fse_dec: Option<crate::entropy::fse::FseDecoder<'a>>,
    lit_fse_blocks_dec: Option<crate::entropy::fse::BlockFseDecoder<'a>>,
    lit_fse_tables: Vec<crate::entropy::fse::FseTable>,
    lit_bits: Option<HuffmanBitReader<'a>>,
    lit_adapt_model: Option<crate::entropy::rc::LitModel>,
    lit_mix_model: Option<crate::entropy::rc::MixedLitModel>,
    lit_mix3_model: Option<crate::entropy::rc::SplitLitModel3>,
    lit_mx_model: Option<crate::entropy::litmix::CountLit3>,
    lit_sparse: u8,
    lit_adapt_rc: Option<crate::entropy::rc::RangeDecoder<'a>>,
    lit_models: Vec<Model>,
    lit_codecs: Vec<HuffmanCodec>,
    prev_was_lit: bool,
    last_match_off: u32,
    has_match: bool,
    lit_i: usize,
    stats: Stats,
}

impl Consumer<'_> {
    #[inline(always)]
    fn step(&mut self, flag: u8, len: u32, off: u32) -> Result<()> {
        match flag {
            flags::LIT => {
                let n = self.out.len();
                let b1 = if n >= 1 { self.out[n - 1] } else { 0 };
                let b2 = if n >= 2 { self.out[n - 2] } else { 0 };
                let ctx = if self.version >= 4 {
                    lit_ctx(self.bits, self.prev_was_lit, b1, b2)
                } else {
                    lit_ctx_legacy(self.bits, self.prev_was_lit, b1, b2)
                };
                let b = if let Some(model) = self.lit_mx_model.as_mut() {
                    let matched = if self.has_match && (self.last_match_off as usize) <= n {
                        Some(self.out[n - self.last_match_off as usize])
                    } else {
                        None
                    };
                    // SAFETY: the range decoder exists whenever a literal model does.
                    let rc = unsafe { self.lit_adapt_rc.as_mut().unwrap_unchecked() };
                    let ctx2 = ((b1 as usize) << 1) | (self.prev_was_lit as usize);
                    let ctx3 = ((b1 as usize) << 4) | ((b2 >> 4) as usize);
                    let c1 = if self.lit_sparse == 0 {
                        ctx
                    } else {
                        crate::entropy::litmix::sparse_ctx(
                            self.lit_sparse,
                            &self.out,
                            self.prev_was_lit,
                        )
                    };
                    model.decode(rc, [c1, ctx2, ctx3], matched)
                } else if self.lit_mix3 {
                    let matched = self.matched_literal();
                    let ctx2 = ((b1 as usize) << 1) | (self.prev_was_lit as usize);
                    let ctx3 = ((b1 as usize) << 4) | ((b2 >> 4) as usize);
                    // SAFETY: header validation and the constructor guarantee the model and
                    let model = unsafe { self.lit_mix3_model.as_mut().unwrap_unchecked() };
                    let rc = unsafe { self.lit_adapt_rc.as_mut().unwrap_unchecked() };
                    model.decode(rc, ctx, ctx2, ctx3, matched)
                } else if self.lit_mix {
                    let matched = self.matched_literal();
                    let ctx2 = ((b1 as usize) << 1) | (self.prev_was_lit as usize);
                    let model = unsafe { self.lit_mix_model.as_mut().unwrap_unchecked() };
                    let rc = unsafe { self.lit_adapt_rc.as_mut().unwrap_unchecked() };
                    model.decode(rc, ctx, ctx2, matched)
                } else if self.lit_adaptive {
                    let matched = self.matched_literal();
                    let actx = if self.lit_actx_exact {
                        ((b1 as usize) << 1) | (self.prev_was_lit as usize)
                    } else {
                        ctx
                    };
                    let model = unsafe { self.lit_adapt_model.as_mut().unwrap_unchecked() };
                    let rc = unsafe { self.lit_adapt_rc.as_mut().unwrap_unchecked() };
                    model.decode(rc, actx, matched)
                } else if self.lit_huffman {
                    let r = self
                        .lit_bits
                        .as_mut()
                        .ok_or_else(|| Error::CorruptStream("literal stream exhausted".into()))?;
                    self.lit_codecs[ctx].decode_one(r)?
                } else if self.lit_fse_blocks {
                    self.lit_fse_blocks_dec
                        .as_mut()
                        .ok_or_else(|| Error::CorruptStream("literal stream exhausted".into()))?
                        .decode(ctx as u8)?
                } else if self.lit_fse {
                    let table = &self.lit_fse_tables[ctx];
                    self.lit_fse_dec
                        .as_mut()
                        .ok_or_else(|| Error::CorruptStream("literal stream exhausted".into()))?
                        .decode(table)
                } else {
                    self.lit_dec
                        .as_mut()
                        .ok_or_else(|| Error::CorruptStream("literal stream exhausted".into()))?
                        .decode(&self.lit_models[ctx])?
                };
                self.out.push(b);
                self.prev_was_lit = true;
                self.has_match = false;
                self.lit_i += 1;
                self.stats.literals += 1;
                self.stats.literal_bytes += 1;
            }
            flags::MATCH_NEW | flags::MATCH_LDM => {
                self.copy_match_checked(off, len)?;
                self.stats.matches += 1;
                self.stats.match_len_sum += len as u64;
                self.stats.match_len_over64 += (len > 64) as u64;
                if flag == flags::MATCH_LDM {
                    self.stats.ldm_matches += 1;
                    self.stats.ldm_bytes += len as u64;
                } else {
                    self.stats.matched_bytes += len as u64;
                }
            }
            _ => {
                self.copy_match_checked(off, len)?;
                self.stats.matches += 1;
                self.stats.rep_matches += 1;
                self.stats.matched_bytes += len as u64;
                self.stats.match_len_sum += len as u64;
                self.stats.match_len_over64 += (len > 64) as u64;
            }
        }
        if self.out.len() - self.floor > self.max_out {
            return Err(Error::CorruptStream(
                "chunk expanded past its declared length".into(),
            ));
        }
        Ok(())
    }

    #[inline(always)]
    fn matched_literal(&self) -> Option<u8> {
        if self.lit_matched_ok && self.has_match && (self.last_match_off as usize) <= self.out.len()
        {
            Some(self.out[self.out.len() - self.last_match_off as usize])
        } else {
            None
        }
    }

    fn copy_match_checked(&mut self, off: u32, len: u32) -> Result<()> {
        if off as usize > self.out.len() {
            return Err(Error::CorruptStream(
                "match distance points before the start of the available history".into(),
            ));
        }
        self.prev_was_lit = false;
        self.last_match_off = off;
        self.has_match = true;
        copy_match(&mut self.out, off as usize, len);
        Ok(())
    }
}

fn produce_meta(
    mut ms: MetaState<'_>,
    flags: std::sync::mpsc::Receiver<Result<Vec<u8>>>,
    tx: std::sync::mpsc::SyncSender<Result<Vec<SeqMeta>>>,
    send_ns: &std::sync::atomic::AtomicU64,
) {
    let mut batch: Vec<SeqMeta> = Vec::with_capacity(META_BATCH);
    for fb in flags {
        let fb = match fb {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(Err(e));
                return;
            }
        };
        for f in fb {
            match ms.next(f) {
                Ok(m) => batch.push(m),
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
            if batch.len() == META_BATCH {
                let full = std::mem::replace(&mut batch, Vec::with_capacity(META_BATCH));
                let t = std::time::Instant::now();
                let sent = tx.send(Ok(full));
                send_ns.fetch_add(
                    t.elapsed().as_nanos() as u64,
                    std::sync::atomic::Ordering::Relaxed,
                );
                if sent.is_err() {
                    return;
                }
            }
        }
    }
    if !batch.is_empty() && tx.send(Ok(batch)).is_err() {
        return;
    }
    if let Err(e) = ms.finish() {
        let _ = tx.send(Err(e));
    }
}

fn max_filtered_len(filter: &Filter, orig_len: usize) -> usize {
    match filter {
        Filter::None
        | Filter::Delta(_)
        | Filter::EvenOdd
        | Filter::CsvTranspose { .. }
        | Filter::X86Bcj
        | Filter::X86Ex { .. }
        | Filter::RecordTranspose { .. } => orig_len,
        Filter::PrefixTranspose { .. } | Filter::PrefixSplit { .. } => {
            orig_len.saturating_add(orig_len / 8).saturating_add(64)
        }
        Filter::IndentStrip { .. } => orig_len,
        Filter::Numbers(w) => orig_len.saturating_mul(*w as usize + 1).saturating_add(64),
        Filter::Transpose { width, .. } => orig_len
            .saturating_mul(*width as usize + 1)
            .saturating_add(64),
        Filter::Deint(inner) => max_filtered_len(inner, orig_len),
        Filter::NumDelta(_, inner) => max_filtered_len(inner, orig_len),
        Filter::TsDelta(_, inner) => max_filtered_len(inner, orig_len),
        Filter::WordToken | Filter::WordDict(_) => orig_len.saturating_mul(2).saturating_add(64),
        Filter::LogTemplate => orig_len.saturating_mul(16).saturating_add(64),
    }
}

pub fn decode_chunk_with(
    payload: &[u8],
    dict: &Dictionary,
    pipe_meta: bool,
) -> Result<(Vec<u8>, Stats)> {
    let pipe = match std::env::var("IMPLODE_DEC_PIPE").ok().as_deref() {
        Some("0") => 0u8,
        Some("1") => 1,
        Some("2") => 2,
        _ => u8::from(pipe_meta) * 2,
    };
    if payload.len() < 2 {
        return Err(Error::CorruptStream("chunk payload too short".into()));
    }
    let backend = Backend::from_u8(payload[0])?;
    let version = payload[1];
    if !(CHUNK_VERSION_MIN..=CHUNK_VERSION_EXT).contains(&version) {
        return Err(Error::CorruptStream(format!(
            "chunk payload version {version} mismatch"
        )));
    }
    if backend == Backend::Store {
        return Ok((
            payload[2..].to_vec(),
            Stats {
                stored_raw: true,
                coded_bytes: payload.len() as u64 - 2,
                ..Default::default()
            },
        ));
    }
    if backend == Backend::Cm {
        let limits = kzx::Limits {
            max_output: crate::parallel::MAX_CHUNK_ORIGINAL as u64,
            max_memory: kzx::memory_bytes(kzx::Profile::Generic, CM_MEM_LOG2),
        };
        let out = kzx::decompress(&payload[2..], &limits)
            .map_err(|e| Error::CorruptStream(format!("cm chunk: {e:?}")))?;
        return Ok((
            out,
            Stats {
                coded_bytes: payload.len() as u64 - 2,
                ..Default::default()
            },
        ));
    }

    if backend == Backend::Fast {
        return decode_fast_chunk(&payload[2..], dict, payload.len());
    }

    let mut p = &payload[2..];
    let modes: u8 = if version >= CHUNK_VERSION_MODES {
        if p.is_empty() {
            return Err(Error::CorruptStream("missing stream modes byte".into()));
        }
        let m = p[0];
        p = &p[1..];
        m
    } else if version >= CHUNK_VERSION_HUFF {
        MODE_LIT_HUFF
    } else {
        0
    };
    let ext: u8 = if version >= CHUNK_VERSION_EXT {
        let e = *p
            .first()
            .ok_or_else(|| Error::CorruptStream("missing ext byte".into()))?;
        p = &p[1..];
        let sparse = (e >> EXT_SPARSE_SHIFT) & 3;
        if e & 3 > 2 || e & !EXT_KNOWN != 0 || sparse > 2 || (sparse != 0 && e & EXT_LITMIX == 0) {
            return Err(Error::CorruptStream("bad ext byte".into()));
        }
        e
    } else {
        0
    };
    let rec = if ext & EXT_REC != 0 {
        let stride = get_varint(&mut p)?;
        let phase = get_varint(&mut p)?;
        if !REC_STRIDE.contains(&(stride.min(1 << 20) as usize)) || phase >= stride {
            return Err(Error::CorruptStream("bad record stride".into()));
        }
        Some((stride as usize, phase as usize))
    } else {
        None
    };
    let lit_mx = ext & EXT_LITMIX != 0;
    let orig_len = get_varint(&mut p)? as usize;
    let _ldm_on = get_varint(&mut p)? != 0;
    let mz = get_varint(&mut p)? as u32;
    let min_match = (mz & 0xFF) as usize;
    let _rep_count = ((mz >> 8) & 0xFF) as usize;
    let bits = get_varint(&mut p)? as u32;
    let n_seq = get_varint(&mut p)? as usize;
    let dict_len = get_varint(&mut p)? as usize;
    let (filter, rest) = read_filter_header(p)?;
    p = rest;
    if version < 5 && filter != Filter::None {
        return Err(Error::CorruptStream(
            "filter not supported for this chunk version".into(),
        ));
    }
    if version < 6 && matches!(filter, Filter::Transpose { .. }) {
        return Err(Error::CorruptStream(
            "transpose filter needs chunk version 6".into(),
        ));
    }
    if version < 17 && matches!(filter, Filter::PrefixSplit { .. }) {
        return Err(Error::CorruptStream(
            "prefix split filter needs chunk version 17".into(),
        ));
    }
    if version < 17 && matches!(filter, Filter::Deint(_)) {
        return Err(Error::CorruptStream(
            "deint filter needs chunk version 17".into(),
        ));
    }

    if !(3..=8).contains(&min_match) {
        return Err(Error::CorruptStream("bad min_match in chunk header".into()));
    }
    if bits > 8 {
        return Err(Error::CorruptStream(
            "bad literal context bits in chunk header".into(),
        ));
    }
    if orig_len > crate::parallel::MAX_CHUNK_ORIGINAL as usize {
        return Err(Error::TooLarge(format!(
            "chunk declares {orig_len} bytes, over the {} byte limit",
            crate::parallel::MAX_CHUNK_ORIGINAL
        )));
    }
    if n_seq > orig_len.saturating_add(1) {
        return Err(Error::CorruptStream(
            "sequence count exceeds input length".into(),
        ));
    }
    if dict_len != dict.payload.len() {
        return Err(Error::CorruptStream(format!(
            "chunk was compressed against a {} byte dictionary, decoder was given {} bytes",
            dict_len,
            dict.payload.len()
        )));
    }

    let n_ctx = get_varint(&mut p)? as usize;
    if n_ctx != (1usize << bits) {
        return Err(Error::CorruptStream(
            "literal context count mismatch".into(),
        ));
    }
    let mut lit_models = Vec::new();
    let mut lit_codecs: Vec<HuffmanCodec> = Vec::new();
    let lit_huffman = modes & MODE_LIT_HUFF != 0;
    let lit_fse_blocks = backend == Backend::FseBlocks;
    let lit_fse = backend == Backend::Fse || lit_fse_blocks;
    if lit_fse && version < CHUNK_VERSION_FSE {
        return Err(Error::CorruptStream(
            "FSE literals need chunk version 20".into(),
        ));
    }
    if lit_fse_blocks && version < CHUNK_VERSION_FSE_BLOCKS {
        return Err(Error::CorruptStream(
            "block FSE literals need chunk version 21".into(),
        ));
    }
    let lit_adaptive = modes & MODE_LIT_ADAPT != 0;
    let len_adapt = modes & MODE_LEN_ADAPT != 0;
    let off_adapt = modes & MODE_OFF_ADAPT != 0;
    let lit_matched_ok = version >= CHUNK_VERSION_MATCHED;
    let flag_order1 = modes & MODE_FLAG_ORDER1 != 0;
    let lit_actx_exact = modes & MODE_LIT_ACTX != 0;
    let lit_mix = modes & MODE_LIT_MIX != 0;
    let lit_mix3 = modes & MODE_LIT_MIX3 != 0;
    if lit_actx_exact && version < CHUNK_VERSION_ACTX {
        return Err(Error::CorruptStream(
            "exact literal context needs chunk version 13".into(),
        ));
    }
    if lit_mix && version < CHUNK_VERSION_MIX {
        return Err(Error::CorruptStream(
            "mixed literal model needs chunk version 14".into(),
        ));
    }
    if lit_mix3 && version < CHUNK_VERSION_MIX3 {
        return Err(Error::CorruptStream(
            "3-model literal model needs chunk version 15".into(),
        ));
    }
    if (lit_mix || lit_mix3 || lit_mx) && !lit_adaptive {
        return Err(Error::CorruptStream(
            "mixed literal model needs adaptive literals".into(),
        ));
    }
    if lit_adaptive && version < CHUNK_VERSION_ADAPT {
        return Err(Error::CorruptStream(
            "adaptive literals need chunk version 10".into(),
        ));
    }
    if (len_adapt || off_adapt) && version < CHUNK_VERSION_ADAPT2 {
        return Err(Error::CorruptStream(
            "adaptive length/offset streams need chunk version 12".into(),
        ));
    }
    if lit_adaptive {
    } else if lit_huffman {
        let (codecs, rest) = deserialize_tables(p, n_ctx)?;
        lit_codecs = codecs;
        p = rest;
    } else if lit_fse_blocks {
    } else {
        lit_models = Vec::with_capacity(n_ctx);
        for _ in 0..n_ctx {
            let (m, rest) = Model::read_split(p)?;
            lit_models.push(m);
            p = rest;
        }
    }
    let mut flag_models: Vec<Model> = Vec::new();
    let mut flag_model_single: Option<Model> = None;
    let flag_ctx = ext & EXT_FLAG_CTX != 0;
    if flag_ctx {
        for _ in 0..FlagHist::N_CTX {
            let (m, rest) = Model::read_split(p)?;
            if m.alphabet != flags::N {
                return Err(Error::CorruptStream("bad flag model alphabet".into()));
            }
            flag_models.push(m);
            p = rest;
        }
    } else if flag_order1 {
        flag_models.reserve(flags::N);
        for _ in 0..flags::N {
            let (m, rest) = Model::read_split(p)?;
            if m.alphabet != flags::N {
                return Err(Error::CorruptStream("bad flag model alphabet".into()));
            }
            flag_models.push(m);
            p = rest;
        }
    } else {
        let (m, rest) = Model::read_split(p)?;
        if m.alphabet != flags::N {
            return Err(Error::CorruptStream("bad flag model alphabet".into()));
        }
        flag_model_single = Some(m);
        p = rest;
    }
    let is_v2 = version >= 2;
    let is_v3 = version >= 3;
    let is_v7 = version >= 7;
    let (len_new_model, len_rep_model): (Model, Model) = if len_adapt {
        (
            Model::from_histogram(LEN_ALPHABET, &[1u32; LEN_ALPHABET]),
            Model::from_histogram(LEN_ALPHABET, &[1u32; LEN_ALPHABET]),
        )
    } else {
        let (m, rest) = Model::read_split(p)?;
        p = rest;
        let rep = if is_v2 {
            let (m2, rest2) = Model::read_split(p)?;
            p = rest2;
            m2
        } else {
            Model::from_histogram(LEN_ALPHABET, &[1u32; LEN_ALPHABET])
        };
        (m, rep)
    };
    let off_models = if off_adapt {
        Vec::new()
    } else {
        let mut v = Vec::with_capacity(OFF_CTX_ROWS);
        for _ in 0..OFF_CTX_ROWS {
            let (m, rest) = Model::read_split(p)?;
            v.push(m);
            p = rest;
        }
        v
    };
    let off_low_model = if version >= CHUNK_VERSION_LOW {
        let (m, rest) = Model::read_split(p)?;
        if m.alphabet != 16 {
            return Err(Error::CorruptStream("bad low-nibble model alphabet".into()));
        }
        p = rest;
        m
    } else {
        Model::from_histogram(16, &[1u32; 16])
    };

    let flag_bytes = take_stream(&mut p)?;
    let lit_bytes = take_stream(&mut p)?;
    let len_bytes = take_stream(&mut p)?;
    let off_bytes = take_stream(&mut p)?;
    let empty: &[u8] = &[];
    let (rep_bytes, low_bytes, bit_bytes): (&[u8], &[u8], &[u8]) = if is_v2 {
        let r = take_stream(&mut p)?;
        let l = if version >= CHUNK_VERSION_LOW {
            take_stream(&mut p)?
        } else {
            empty
        };
        let b = take_stream(&mut p)?;
        (r, l, b)
    } else {
        (empty, empty, take_stream(&mut p)?)
    };
    let rec_bytes = if rec.is_some() {
        take_stream(&mut p)?
    } else {
        empty
    };
    if !p.is_empty() {
        return Err(Error::CorruptStream(
            "trailing bytes after chunk streams".into(),
        ));
    }

    let stream_flags =
        pipe == 2 && len_adapt && off_adapt && (lit_huffman || lit_adaptive || lit_fse);
    let mut flag_dec = FlagDec {
        dec: RansDecoder::new(flag_bytes)?,
        models: flag_models,
        single: flag_model_single,
        ctx: flag_ctx,
        hist: FlagHist::default(),
        prev: 0,
        counts: [0; flags::N],
    };
    let mut flag_syms: Vec<u8> = Vec::new();
    if !stream_flags {
        flag_syms.reserve(n_seq);
        flag_dec.run(n_seq, &mut flag_syms)?;
        flag_dec.dec.expect_end()?;
    }
    let c = flag_dec.counts;
    let n_lit = c[flags::LIT as usize];
    let n_len_new = c[flags::MATCH_NEW as usize] + c[flags::MATCH_LDM as usize];
    let n_rep = c.iter().sum::<usize>() - n_lit - n_len_new;
    let n_off = n_len_new;
    let n_len = if is_v2 { n_len_new } else { n_len_new + n_rep };
    let n_rep_stream = if is_v2 { n_rep } else { 0 };

    let lit_dec = if !lit_huffman && !lit_adaptive && !lit_fse && n_lit > 0 {
        Some(RansDecoder::new(lit_bytes)?)
    } else {
        if !lit_huffman && !lit_adaptive && !lit_fse && !lit_bytes.is_empty() {
            return Err(Error::CorruptStream(
                "unexpected literal stream bytes".into(),
            ));
        }
        None
    };
    let lit_fse_dec = if lit_fse && !lit_fse_blocks {
        Some(crate::entropy::fse::FseDecoder::new(lit_bytes)?)
    } else {
        None
    };
    let lit_fse_tables: Vec<crate::entropy::fse::FseTable> = if lit_fse && !lit_fse_blocks {
        lit_models
            .iter()
            .map(|m| crate::entropy::fse::FseTable::new(m, 12))
            .collect()
    } else {
        Vec::new()
    };
    let lit_fse_blocks_dec = if lit_fse_blocks {
        Some(crate::entropy::fse::BlockFseDecoder::new(lit_bytes)?)
    } else {
        None
    };
    let lit_bits = if lit_huffman {
        Some(HuffmanBitReader::new(lit_bytes))
    } else {
        None
    };
    let lit_adapt_model = if lit_adaptive && !lit_mix {
        Some(crate::entropy::rc::LitModel::new_with_move(
            if lit_actx_exact { 512 } else { n_ctx },
            decode_move_bits(version),
        ))
    } else {
        None
    };
    let lit_mix_model = if lit_adaptive && lit_mix {
        Some(crate::entropy::rc::MixedLitModel::new_with_move(
            n_ctx,
            512,
            decode_move_bits(version),
        ))
    } else {
        None
    };
    let lit_sparse = (ext >> EXT_SPARSE_SHIFT) & 3;
    let lit_mx_model = lit_mx.then(|| {
        let c1 = if lit_sparse == 0 {
            n_ctx
        } else {
            crate::entropy::litmix::SPARSE_CTXS
        };
        crate::entropy::litmix::CountLit3::new(c1, 512, 4096)
    });
    let lit_mix3_model = if lit_adaptive && lit_mix3 && !lit_mx {
        Some(crate::entropy::rc::SplitLitModel3::new_with_move(
            n_ctx,
            512,
            4096,
            decode_move_bits(version),
        ))
    } else {
        None
    };
    let lit_adapt_rc = if lit_adaptive {
        Some(crate::entropy::rc::RangeDecoder::new(lit_bytes))
    } else {
        None
    };
    let len_ctx = if version >= CHUNK_VERSION_EXT {
        ext & 3
    } else if version >= CHUNK_VERSION_MOVE4 {
        version - CHUNK_VERSION_MOVE4
    } else if version >= CHUNK_VERSION_FSE {
        0
    } else if version >= CHUNK_VERSION_LEN_CTX3 {
        2
    } else if version >= CHUNK_VERSION_LEN_CTX {
        1
    } else {
        0
    };
    let mut meta = MetaState::new(
        is_v2,
        is_v3,
        is_v7,
        len_ctx,
        len_adapt,
        off_adapt,
        n_len,
        n_off,
        n_rep_stream,
        len_new_model,
        len_rep_model,
        off_models,
        off_low_model,
        version >= CHUNK_VERSION_LOW,
        len_bytes,
        off_bytes,
        rep_bytes,
        low_bytes,
        bit_bytes,
        decode_move_bits(version),
        rec,
        rec_bytes,
    )?;
    let max_out = max_filtered_len(&filter, orig_len);
    let floor = dict.payload.len();
    let mut cons = Consumer {
        out: Vec::with_capacity(floor + orig_len),
        floor,
        version,
        bits,
        max_out,
        lit_matched_ok,
        lit_actx_exact,
        lit_mix,
        lit_mix3,
        lit_huffman,
        lit_fse,
        lit_fse_blocks,
        lit_adaptive,
        lit_dec,
        lit_fse_dec,
        lit_fse_blocks_dec,
        lit_fse_tables,
        lit_bits,
        lit_adapt_model,
        lit_mix_model,
        lit_mix3_model,
        lit_mx_model,
        lit_sparse,
        lit_adapt_rc,
        lit_models,
        lit_codecs,
        prev_was_lit: false,
        last_match_off: 0,
        has_match: false,
        lit_i: 0,
        stats: Stats::default(),
    };
    cons.out.extend_from_slice(&dict.payload);

    let cons = match pipe {
        2 => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<SeqMeta>>>(META_QUEUE);
            let prod_ns = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let send_ns = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let pn = std::sync::Arc::clone(&prod_ns);
            let sn = std::sync::Arc::clone(&send_ns);
            let cons = std::thread::scope(move |s| {
                let (ftx, frx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>>>(META_QUEUE);
                if stream_flags {
                    s.spawn(move || {
                        let mut left = n_seq;
                        while left > 0 {
                            let k = left.min(META_BATCH);
                            let mut v = Vec::with_capacity(k);
                            let r = flag_dec.run(k, &mut v).map(|()| v);
                            let bad = r.is_err();
                            if ftx.send(r).is_err() || bad {
                                return;
                            }
                            left -= k;
                        }
                        if let Err(e) = flag_dec.dec.expect_end() {
                            let _ = ftx.send(Err(e));
                        }
                    });
                } else {
                    let _ = ftx.send(Ok(flag_syms));
                    drop(ftx);
                }
                s.spawn(move || {
                    let t = std::time::Instant::now();
                    produce_meta(meta, frx, tx, &sn);
                    pn.store(
                        t.elapsed().as_nanos() as u64,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                });
                for res in rx {
                    let batch = res?;
                    for m in &batch {
                        cons.step(m.flag, m.len, m.off)?;
                    }
                }
                Ok::<_, Error>(cons)
            })?;
            if std::env::var_os("IMPLODE_TRACE").is_some() {
                let p = prod_ns.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0;
                let w = send_ns.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0;
                eprintln!(
                    "IMPLODE_DEC_PIPE mode=2 producer_us={p:.1} send_wait_us={w:.1} \
                     send_wait_pct={:.1}%",
                    100.0 * w / p.max(1.0)
                );
            }
            cons
        }
        1 => {
            let mut it = flag_syms.into_iter();
            let mut batch: Vec<SeqMeta> = Vec::with_capacity(META_BATCH);
            let mut fill_ns = 0u128;
            let mut seqs = 0usize;
            let t0 = std::time::Instant::now();
            loop {
                let t = std::time::Instant::now();
                let more = fill_meta(&mut meta, &mut it, &mut batch)?;
                fill_ns += t.elapsed().as_nanos();
                if !more {
                    break;
                }
                seqs += batch.len();
                for m in &batch {
                    cons.step(m.flag, m.len, m.off)?;
                }
            }
            meta.finish()?;
            let total_us = t0.elapsed().as_secs_f64() * 1e6;
            let fill_us = fill_ns as f64 / 1000.0;
            eprintln!(
                "IMPLODE_DEC_PIPE mode=1 seqs={seqs} fill_us={fill_us:.1} \
                 consume_us={:.1} total_us={total_us:.1} produc={:.1}%",
                total_us - fill_us,
                100.0 * fill_us / total_us
            );
            cons
        }
        _ => {
            for f in flag_syms {
                let m = meta.next(f)?;
                cons.step(m.flag, m.len, m.off)?;
            }
            meta.finish()?;
            cons
        }
    };
    let Consumer {
        mut out,
        mut stats,
        lit_dec,
        lit_i,
        ..
    } = cons;

    if let Some(d) = lit_dec.as_ref() {
        d.expect_end()?;
    }
    debug_assert!(stream_flags || lit_i == n_lit);

    if out.len() < floor {
        return Err(Error::CorruptStream(format!(
            "chunk produced {} bytes before a {} byte dictionary prefix",
            out.len(),
            floor
        )));
    }
    out.drain(..floor);
    let out = filter.undo_owned(out)?;
    if out.len() != orig_len {
        return Err(Error::CorruptStream(format!(
            "chunk produced {} bytes, header declared {orig_len}",
            out.len()
        )));
    }
    stats.coded_bytes = payload.len() as u64;
    Ok((out, stats))
}

// faster. somehow. claude said so and the benchmark agreed so whatever
fn decode_fast_chunk(mut p: &[u8], dict: &Dictionary, coded: usize) -> Result<(Vec<u8>, Stats)> {
    let orig_len = get_varint(&mut p)? as usize;
    let dict_len = get_varint(&mut p)? as usize;
    let (filter, body) = read_filter_header(p)?;
    if orig_len > crate::parallel::MAX_CHUNK_ORIGINAL as usize {
        return Err(Error::TooLarge(format!(
            "chunk declares {orig_len} bytes, over the {} byte limit",
            crate::parallel::MAX_CHUNK_ORIGINAL
        )));
    }
    if dict_len != dict.payload.len() {
        return Err(Error::CorruptStream(format!(
            "chunk was compressed against a {} byte dictionary, decoder was given {} bytes",
            dict_len,
            dict.payload.len()
        )));
    }
    let floor = dict.payload.len();
    let mut out = Vec::with_capacity(floor + orig_len);
    out.extend_from_slice(&dict.payload);
    fastlz::decode(body, &mut out, floor + max_filtered_len(&filter, orig_len))?;
    out.drain(..floor);
    let out = filter.undo_owned(out)?;
    if out.len() != orig_len {
        return Err(Error::CorruptStream(format!(
            "chunk produced {} bytes, header declared {orig_len}",
            out.len()
        )));
    }
    Ok((
        out,
        Stats {
            coded_bytes: coded as u64,
            ..Default::default()
        },
    ))
}

pub fn decode_chunk(payload: &[u8], dict: &Dictionary) -> Result<(Vec<u8>, Stats)> {
    decode_chunk_with(payload, dict, false)
}

#[allow(clippy::too_many_arguments)]
fn get_len(
    adapt: bool,
    am: &mut Option<crate::entropy::rc::BitTreeModel>,
    arc: &mut Option<crate::entropy::rc::RangeDecoder<'_>>,
    dec: &mut Option<RansDecoder<'_>>,
    bits: &mut BitReader<'_>,
    model: &Model,
    v3: bool,
    v7: bool,
    ctx: usize,
) -> Result<u32> {
    let c = if adapt {
        am.as_mut()
            .ok_or_else(|| Error::CorruptStream("length stream exhausted".into()))?
            .decode(
                arc.as_mut()
                    .ok_or_else(|| Error::CorruptStream("length stream exhausted".into()))?,
                ctx,
            )
    } else {
        dec.as_mut()
            .ok_or_else(|| Error::CorruptStream("length stream exhausted".into()))?
            .decode(model)? as usize
    };
    let eb = if v7 {
        len_extra_bits(c)
    } else if v3 {
        len_extra_bits_v3(c)
    } else {
        len_extra_bits_v1(c)
    };
    let extra = if eb > 0 { bits.get(eb)? } else { 0 };
    len_decode_v(c, extra, v3, v7)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn get_off_code(
    adapt: bool,
    am: &mut Option<crate::entropy::rc::BitTreeModel>,
    arc: &mut Option<crate::entropy::rc::RangeDecoder<'_>>,
    dec: &mut Option<RansDecoder<'_>>,
    models: &[Model],
    ctx: usize,
) -> Result<usize> {
    if adapt {
        Ok(am
            .as_mut()
            .ok_or_else(|| Error::CorruptStream("offset stream exhausted".into()))?
            .decode(
                arc.as_mut()
                    .ok_or_else(|| Error::CorruptStream("offset stream exhausted".into()))?,
                ctx,
            ))
    } else {
        Ok(dec
            .as_mut()
            .ok_or_else(|| Error::CorruptStream("offset stream exhausted".into()))?
            .decode(&models[ctx % OFF_CTX_ROWS])? as usize)
    }
}

fn take_stream<'a>(p: &mut &'a [u8]) -> Result<&'a [u8]> {
    let n = get_varint(p)? as usize;
    if p.len() < n {
        return Err(Error::CorruptStream(
            "chunk stream is longer than the payload".into(),
        ));
    }
    let (head, tail) = p.split_at(n);
    *p = tail;
    Ok(head)
}

#[inline]
fn copy_match(out: &mut Vec<u8>, off: usize, len: u32) {
    let len = len as usize;
    debug_assert!(off >= 1 && off <= out.len());
    out.reserve(len);
    // SAFETY: `reserve(len)` guarantees `out` has capacity for `len` more bytes, so
    unsafe {
        let base = out.as_mut_ptr();
        let mut dst = base.add(out.len());
        let mut src = base.add(out.len() - off);
        if off >= len {
            std::ptr::copy_nonoverlapping(src, dst, len);
        } else {
            for _ in 0..len {
                std::ptr::write(dst, std::ptr::read(src));
                dst = dst.add(1);
                src = src.add(1);
            }
        }
        out.set_len(out.len() + len);
    }
}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub(crate) fn get_varint(b: &mut &[u8]) -> Result<u64> {
    let mut v: u64 = 0;
    let mut shift = 0u32;
    loop {
        if b.is_empty() {
            return Err(Error::CorruptStream("truncated varint".into()));
        }
        let byte = b[0];
        *b = &b[1..];
        if shift >= 64 {
            return Err(Error::CorruptStream("varint overflows 64 bits".into()));
        }
        v |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mode;

    fn empty_dict() -> Dictionary {
        Dictionary {
            id: 0,
            payload: vec![],
            fingerprint: 0,
            corpus_bytes: 0,
        }
    }

    #[test]
    fn record_offsets_detect_and_round_trip() {
        let data = include_bytes!("../../tests/data/fixture_records324k.bin");
        assert_eq!(record_stride(data), Some((270, 0)));
        assert_eq!(record_stride(&data[5..]), Some((270, 5)));
        assert_eq!(
            record_stride(include_bytes!("../../tests/data/fixture_log200k.bin")),
            None
        );
        let p = GenericTextBinaryPipeline::new(4);
        let r = p
            .compress_chunk(data, &empty_dict(), Mode::Neutron, data.len())
            .unwrap();
        assert_eq!(r.payload[1], CHUNK_VERSION_EXT);
        assert_ne!(
            r.payload[3] & EXT_REC,
            0,
            "fixture must take record offsets"
        );
        let (back, _) = p.decompress_chunk(&r.payload, &empty_dict()).unwrap();
        assert_eq!(back.as_slice(), data.as_slice());
        let mut bad = r.payload.clone();
        bad[4] = 0x05;
        assert!(p.decompress_chunk(&bad, &empty_dict()).is_err());
    }

    #[test]
    fn hadron_picks_cm_on_text_and_round_trips() {
        let text = include_bytes!("../../tests/data/fixture_text256k.bin");
        let p = GenericTextBinaryPipeline::new(0);
        let r = p
            .compress_chunk(text, &empty_dict(), Mode::Hadron, text.len())
            .unwrap();
        assert_eq!(r.payload[0], Backend::Cm as u8, "CM should beat LZ on text");
        let (back, _) = decode_chunk(&r.payload, &empty_dict()).unwrap();
        assert_eq!(back.as_slice(), text.as_slice());
    }

    fn fast_payload(data: &[u8], mode: Mode, dict: &Dictionary) -> Vec<u8> {
        let mut p = GenericTextBinaryPipeline::new(2);
        p.fast_backend = true;
        p.compress_chunk(data, dict, mode, data.len())
            .expect("compress")
            .payload
    }

    #[test]
    fn fast_backend_round_trips_every_shape() {
        let text = include_bytes!("../../tests/data/fixture_text256k.bin");
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let random: Vec<u8> = (0..70_000)
            .map(|_| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng as u8
            })
            .collect();
        let runs: Vec<u8> = (0..300_000u32).map(|i| (i / 997) as u8).collect();
        let short_period: Vec<u8> = b"ab".repeat(50_000);
        let mixed: Vec<u8> = [&text[..100_000], &random[..], &runs[..120_000]].concat();
        for (name, data) in [
            ("empty", &b""[..]),
            ("one", &b"x"[..]),
            ("tiny", &b"abcabcabcabd"[..]),
            ("text", &text[..]),
            ("random", &random[..]),
            ("runs", &runs[..]),
            ("short period", &short_period[..]),
            ("mixed", &mixed[..]),
        ] {
            for mode in [Mode::Fast, Mode::Balanced, Mode::Neutron] {
                let payload = fast_payload(data, mode, &empty_dict());
                let (back, _) = decode_chunk(&payload, &empty_dict()).expect(name);
                assert_eq!(back, data, "{name} / {mode:?}");
            }
        }
        assert_eq!(
            fast_payload(text, Mode::Neutron, &empty_dict())[0],
            Backend::Fast as u8
        );
    }

    #[test]
    fn fast_backend_uses_the_dictionary_prefix() {
        let text = include_bytes!("../../tests/data/fixture_text256k.bin");
        let dict = Dictionary {
            id: 7,
            payload: text[..64 << 10].to_vec(),
            fingerprint: 0,
            corpus_bytes: 0,
        };
        let data = &text[..96 << 10];
        let payload = fast_payload(data, Mode::Neutron, &dict);
        assert_eq!(decode_chunk(&payload, &dict).unwrap().0, data);
        assert!(decode_chunk(&payload, &empty_dict()).is_err());
    }

    #[test]
    fn corrupt_fast_chunks_never_panic() {
        let text = include_bytes!("../../tests/data/fixture_text256k.bin");
        let payload = fast_payload(&text[..40_000], Mode::Neutron, &empty_dict());
        assert_eq!(payload[0], Backend::Fast as u8);
        let step = (payload.len() / 1500).max(1);
        for i in (0..payload.len()).step_by(step) {
            for flip in [0x01u8, 0x80, 0xFF] {
                let mut bad = payload.clone();
                bad[i] ^= flip;
                if let Ok((out, _)) = decode_chunk(&bad, &empty_dict()) {
                    assert_eq!(out.len(), 40_000);
                }
            }
            let _ = decode_chunk(&payload[..i], &empty_dict());
        }
    }

    #[test]
    fn corrupt_cm_chunk_is_an_error() {
        for body in [&[][..], &[0xFF; 64][..], &[1, 2, 3, 4, 5, 6, 7, 8][..]] {
            let mut payload = vec![Backend::Cm as u8, CHUNK_VERSION];
            payload.extend_from_slice(body);
            assert!(decode_chunk(&payload, &empty_dict()).is_err());
        }
    }

    #[test]
    fn chunk_header_size_is_bounded_before_allocation() {
        let mut payload = vec![1u8, CHUNK_VERSION];
        put_varint(&mut payload, 1 << 40);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0x0403);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        payload.push(0);
        let err = decode_chunk(&payload, &empty_dict()).unwrap_err();
        assert!(matches!(err, crate::Error::TooLarge(_)), "{err:?}");
    }

    fn assert_parse_reproduces_input(label: &str, data: &[u8], mode: Mode, level: u8) {
        let params = parse_params(mode, level, data.len());
        let buf = data.to_vec();
        let models = Models::build(&estimate_hist(&buf, 0, &params), &[]);
        let seqs = parse(&buf, 0, &params, mode, Some(&models));
        let where_ = format!("{label} / {mode:?} / level {level}");

        let mut out: Vec<u8> = Vec::new();
        let mut reps = Reps::new();
        for (i, s) in seqs.iter().enumerate() {
            let before = out.len();
            match *s {
                Seq::Lit(b) => out.push(b),
                Seq::New(len, off) => {
                    copy_match(&mut out, off as usize, len);
                    reps.update(off);
                }
                Seq::Rep0(len) | Seq::Rep0Short(len) => {
                    copy_match(&mut out, reps.v[0] as usize, len);
                }
                Seq::Rep(k, len) => {
                    reps.move_to_front(k as usize);
                    copy_match(&mut out, reps.v[0] as usize, len);
                }
                Seq::Ldm(len, off) => {
                    copy_match(&mut out, off as usize, len);
                }
            }
            assert_eq!(
                &out[..],
                &buf[..out.len()],
                "{where_}: parse diverges at seq {i} = {s:?} (output pos {before}, \
                 replay rep state {:?})",
                reps.v
            );
            assert!(
                out.len() <= buf.len(),
                "{where_}: seq {i} = {s:?} overshot the input"
            );
        }
        assert_eq!(out, buf, "{where_}: parse did not cover the whole input");
    }

    #[test]
    fn parse_sequences_reproduce_the_input_in_every_mode() {
        let corpora: Vec<(&str, Vec<u8>)> = vec![
            ("text", sample_text()),
            (
                "ramp",
                (0..50_000u32).map(|i| (i / 7 % 251) as u8).collect(),
            ),
            ("random", {
                let mut x: u32 = 0xdeadbeef;
                (0..50_000)
                    .map(|_| {
                        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                        (x >> 24) as u8
                    })
                    .collect()
            }),
            ("runs", b"aaaaaaaaaaaaaaaaaaaaaaaabbbbcccc".repeat(500)),
            ("short", sample_text()[..2048].to_vec()),
        ];
        for (label, data) in &corpora {
            for mode in Mode::ALL {
                for level in [0u8, 5] {
                    assert_parse_reproduces_input(label, data, mode, level);
                }
            }
        }
    }

    #[test]
    fn windowed_parse_replays_through_global_rep_state() {
        let mut data = Vec::new();
        for i in 0..20000 {
            data.extend_from_slice(
                format!("line {i}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
            );
        }
        for threads in [0usize, 8] {
            let mut params = parse_params(Mode::Balanced, 0, data.len());
            params.threads = threads;
            let buf = data.clone();
            let models = Models::build(&estimate_hist(&buf, 0, &params), &[]);
            let seqs = parse(&buf, 0, &params, Mode::Balanced, Some(&models));
            assert!(
                seqs.iter().any(|s| matches!(s, Seq::Rep(1..=3, _))),
                "threads={threads}: need Rep1+ traffic to test composition"
            );
            let mut out: Vec<u8> = Vec::new();
            let mut reps = Reps::new();
            for (i, s) in seqs.iter().enumerate() {
                match *s {
                    Seq::Lit(b) => out.push(b),
                    Seq::New(len, off) => {
                        copy_match(&mut out, off as usize, len);
                        reps.update(off);
                    }
                    Seq::Rep0(len) | Seq::Rep0Short(len) => {
                        copy_match(&mut out, reps.v[0] as usize, len);
                    }
                    Seq::Rep(k, len) => {
                        reps.move_to_front(k as usize);
                        copy_match(&mut out, reps.v[0] as usize, len);
                    }
                    Seq::Ldm(len, off) => {
                        copy_match(&mut out, off as usize, len);
                    }
                }
                assert_eq!(
                    &out[..],
                    &buf[..out.len()],
                    "threads={threads} diverges at seq {i} = {s:?}"
                );
            }
            assert_eq!(out, buf, "threads={threads} did not cover input");
        }
    }

    #[test]
    fn windowed_repair_keeps_the_worker_local_state() {
        struct Worker {
            data: Vec<u8>,
            seqs: Vec<Seq>,
            reps: Reps,
            split: usize,
        }
        impl Worker {
            fn lit(&mut self, b: u8) {
                self.data.push(b);
                self.seqs.push(Seq::Lit(b));
            }
            fn young(&mut self, len: u32, off: u32) {
                copy_match(&mut self.data, off as usize, len);
                self.seqs.push(Seq::New(len, off));
                self.reps.update(off);
            }
            fn rep(&mut self, k: u8, len: u32) {
                let off = self.reps.v[k as usize];
                copy_match(&mut self.data, off as usize, len);
                self.seqs.push(Seq::Rep(k, len));
                self.reps.move_to_front(k as usize);
            }
            fn rep0(&mut self, len: u32, short: bool) {
                let off = self.reps.v[0];
                copy_match(&mut self.data, off as usize, len);
                self.seqs.push(if short {
                    Seq::Rep0Short(len)
                } else {
                    Seq::Rep0(len)
                });
            }
            fn window(&mut self) {
                self.reps = Reps::new();
                self.split = self.data.len();
            }
        }

        let mut w = Worker {
            data: Vec::new(),
            seqs: Vec::new(),
            reps: Reps::new(),
            split: 0,
        };
        w.lit(b'a');
        w.young(30, 1);
        w.young(30, 3);
        w.young(30, 5);
        w.young(30, 7);
        for i in 0..40u8 {
            w.lit(b'A' + i % 17);
        }
        w.window();
        let split1 = w.split;
        w.rep(1, 2);
        w.rep(2, 12);
        w.rep(3, 12);
        for i in 0..12u8 {
            w.lit(b'k' + i % 5);
        }
        w.window();
        let split2 = w.split;
        w.rep0(10, true);
        w.rep0(6, false);

        let mut seqs = w.seqs;
        let spans = vec![(0, split1), (split1, split2), (split2, w.data.len())];
        repair_window_reps(&mut seqs, &spans, 0);

        let mut out: Vec<u8> = Vec::new();
        let mut reps = Reps::new();
        for (i, s) in seqs.iter().enumerate() {
            match *s {
                Seq::Lit(b) => out.push(b),
                Seq::New(len, off) => {
                    copy_match(&mut out, off as usize, len);
                    reps.update(off);
                }
                Seq::Rep0(len) | Seq::Rep0Short(len) => {
                    copy_match(&mut out, reps.v[0] as usize, len);
                }
                Seq::Rep(k, len) => {
                    reps.move_to_front(k as usize);
                    copy_match(&mut out, reps.v[0] as usize, len);
                }
                Seq::Ldm(len, off) => copy_match(&mut out, off as usize, len),
            }
            assert_eq!(
                &out[..],
                &w.data[..out.len()],
                "repaired stream diverges at seq {i} = {s:?}"
            );
        }
        assert_eq!(
            out.len(),
            w.data.len(),
            "repaired stream did not cover the input"
        );
    }

    fn round_trip(data: &[u8], mode: Mode) {
        let p = GenericTextBinaryPipeline::new(0);
        let empty = Dictionary {
            id: 0,
            payload: vec![],
            fingerprint: 0,
            corpus_bytes: 0,
        };
        let r = p
            .compress_chunk(data, &empty, mode, data.len())
            .expect("compress");
        let (back, _) = p.decompress_chunk(&r.payload, &empty).expect("decompress");
        assert_eq!(
            back,
            data,
            "round trip failed for mode {:?} on {} bytes",
            mode,
            data.len()
        );
    }

    #[test]
    fn metadata_split_matches_inline_decode() {
        let empty = Dictionary {
            id: 0,
            payload: vec![],
            fingerprint: 0,
            corpus_bytes: 0,
        };
        let mut text = sample_text();
        text.truncate(64 * 1024);
        let cases: Vec<Vec<u8>> = vec![
            b"a".to_vec(),
            vec![0u8; 1],
            text,
            (0..8192u32)
                .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
                .collect(),
            b"the quick brown fox ".repeat(4096),
        ];
        for level in [0u8, 3] {
            let p = GenericTextBinaryPipeline::new(level);
            for mode in [Mode::Fast, Mode::Balanced, Mode::Neutron] {
                for data in &cases {
                    let r = p
                        .compress_chunk(data, &empty, mode, data.len())
                        .expect("compress");
                    let (inline, si) =
                        decode_chunk_with(&r.payload, &empty, false).expect("inline decode");
                    let (piped, sp) =
                        decode_chunk_with(&r.payload, &empty, true).expect("split decode");
                    assert_eq!(inline, *data, "inline decode wrong: level {level} {mode:?}");
                    assert_eq!(
                        piped, inline,
                        "split decode differs: level {level} {mode:?}"
                    );
                    assert_eq!(sp, si, "split decode stats differ: level {level} {mode:?}");
                }
            }
        }
    }

    fn sample_text() -> Vec<u8> {
        let mut v = Vec::new();
        for i in 0..4000 {
            v.extend_from_slice(
                format!("line {i}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
            );
        }
        v
    }

    #[test]
    fn dict_priming_moves_unseen_context_prices_toward_dict_bytes() {
        let mut h = Hist::new(2);
        h.lit[0][b'a' as usize] = 1;
        let plain = Models::build(&h, &[]);
        let dict = vec![b'z'; 4096];
        let primed = Models::build(&h, &dict);
        let z = 256 + b'z' as usize;
        let a = 256 + b'a' as usize;
        assert!(
            primed.price_lit[z] < plain.price_lit[z] - 1.0,
            "'z' should be dramatically cheaper primed ({} vs {})",
            primed.price_lit[z],
            plain.price_lit[z]
        );
        assert!(
            primed.price_lit[a] > plain.price_lit[a],
            "'a' (absent from dict) should cost more primed ({} vs {})",
            primed.price_lit[a],
            plain.price_lit[a]
        );
    }

    #[test]
    fn length_code_round_trips_every_length() {
        for len in 3..=MAX_MATCH_LEN {
            let c = len_code(len);
            assert!(c < LEN_ALPHABET, "len {len} -> code {c}");
            let eb = len_extra_bits(c);
            let extra = if eb > 0 { len - len_base(c) } else { 0 };
            if eb > 0 {
                assert!(
                    extra < (1u32 << eb),
                    "len {len} extra {extra} exceeds {eb} bits"
                );
            }
            assert_eq!(len_decode(c, extra).unwrap(), len, "len {len} code {c}");
        }
    }

    #[test]
    fn length_codes_tile_the_range_without_gaps() {
        for len in 3..=MAX_MATCH_LEN {
            let c = len_code(len);
            let base = len_base(c);
            let eb = len_extra_bits(c);
            assert!(len >= base, "len {len} below base {base} for code {c}");
            if eb == 0 {
                assert_eq!(len, base);
            } else {
                assert!(
                    len < base + (1u32 << eb),
                    "len {len} above base+2^{eb} for code {c}"
                );
            }
        }
    }

    #[test]
    fn v3_direct_codes_cover_the_common_hump() {
        for len in 3..=66u32 {
            let c = len_code(len);
            assert_eq!(len_extra_bits(c), 0, "len {len} should be direct in v3");
            assert_eq!(len_decode(c, 0).unwrap(), len);
        }
        let mut covered = 67u32;
        for c in LEN_DIRECT..LEN_ALPHABET_V3 {
            let eb = len_extra_bits_v3(c);
            assert!(eb > 0, "slot code {c} must carry extra bits");
            assert_eq!(len_base_v3(c), covered, "gap before slot code {c}");
            covered += 1u32 << eb;
        }
        assert!(
            covered >= 274,
            "slots must reach past 273, stopped at {covered}"
        );
    }

    #[test]
    fn v7_direct_longs_cover_the_capped_tail() {
        for len in 227..=MAX_MATCH_LEN {
            let c = len_code(len);
            assert!(c >= 70, "len {len} should take a v7 long code, got {c}");
            assert_eq!(len_extra_bits(c), 0, "len {len} should be direct in v7");
            assert_eq!(len_decode(c, 0).unwrap(), len);
        }
        assert_eq!(len_code(227), 70);
        assert_eq!(len_code(MAX_MATCH_LEN), 70 + (MAX_MATCH_LEN - 227) as usize);
        assert_eq!(LEN_ALPHABET, 64 + 6 + (MAX_MATCH_LEN - 227 + 1) as usize);
        for c in 0..70usize {
            assert_eq!(
                len_extra_bits(c),
                len_extra_bits_v3(c),
                "code {c} differs from v3"
            );
            assert_eq!(len_base(c), len_base_v3(c), "code {c} differs from v3");
        }
        assert_eq!(len_decode_v(70, 0, true, false).unwrap(), 227);
        assert_eq!(len_decode_v(70, 0, true, true).unwrap(), 227);
        assert_eq!(len_decode_v(70, 5, true, false).unwrap(), 232);
        assert!(
            len_decode_v(116, 0, true, false).is_err(),
            "v3 alphabet ends at 70"
        );
        assert!(
            len_decode_v(117, 0, true, true).is_err(),
            "code 117 is outside the v7 alphabet"
        );
        assert!(
            len_decode_v(71, 0, false, false).is_err(),
            "code 71 is outside the v1 alphabet"
        );
    }

    #[test]
    fn v1_ladder_still_decodes_its_documented_shape() {
        assert_eq!(len_decode_v(0, 0, false, false).unwrap(), 3);
        assert_eq!(len_decode_v(15, 0, false, false).unwrap(), 18);
        assert_eq!(len_decode_v(16, 0, false, false).unwrap(), 19);
        assert_eq!(len_decode_v(17, 1, false, false).unwrap(), 21);
        assert_eq!(len_decode_v(21, 0, false, false).unwrap(), 50);
        assert_eq!(len_decode_v(23, 127, false, false).unwrap(), 273);
        assert!(
            len_decode_v(24, 0, false, false).is_err(),
            "code 24 is outside the v1 alphabet"
        );
        assert!(
            len_decode_v(23, 128, false, false).is_err(),
            "extra bits must fit the slot"
        );
    }

    #[test]
    fn offset_code_round_trips() {
        for off in 1..=5000u32 {
            let (c, low, extra) = off_encode(off);
            assert!(c < OFF_ALPHABET, "off {off} -> code {c}");
            assert_eq!(off_decode(c, low, extra).unwrap(), off, "off {off}");
        }
        for shift in 0..32u32 {
            for delta in [0u32, 1] {
                let off = (1u32 << shift) + delta;
                if off == 0 {
                    continue;
                }
                let (c, low, extra) = off_encode(off);
                assert!(c < OFF_ALPHABET, "off {off} -> code {c} >= alphabet");
                assert_eq!(off_decode(c, low, extra).unwrap(), off, "off {off}");
            }
        }
    }

    #[test]
    fn offset_decoder_rejects_nonsense() {
        assert!(off_decode(0, 0, 0).is_err(), "distance 0 must be rejected");
        assert!(off_decode(OFF_ALPHABET, 0, 0).is_err());
        assert!(off_decode(1, 16, 0).is_err(), "low bits must be < 16");
    }

    #[test]
    fn lit_ctx_uses_previous_byte_and_previous_token() {
        assert_eq!(lit_ctx(0, false, 0xFF, 0xFF), 0);
        assert_eq!(lit_ctx(0, true, 0x00, 0x00), 0);
        assert_eq!(lit_ctx(1, false, 0xFF, 0xFF), 0);
        assert_eq!(lit_ctx(1, true, 0x00, 0x00), 1);
        for bits in 2..=4u32 {
            for b in [0u8, 0x40, 0xFF] {
                for was in [false, true] {
                    for pp in [0u8, 0xFF] {
                        let c = lit_ctx(bits, was, b, pp);
                        assert!(c < (1usize << bits), "ctx {c} out of range for bits {bits}");
                    }
                }
            }
        }
    }

    #[test]
    fn lit_ctx_groups_character_classes() {
        assert_eq!(lit_ctx(4, false, b'a', 0), lit_ctx(4, false, b'z', 0));
        assert_eq!(lit_ctx(4, false, b'0', 0), lit_ctx(4, false, b'9', 0));
        assert_ne!(lit_ctx(4, false, b'e', 0), lit_ctx(4, false, b'5', 0));
        assert_ne!(lit_ctx(4, false, b'e', 0), lit_ctx(4, false, b' ', 0));
        assert_ne!(lit_ctx(4, false, b'9', 0), lit_ctx(4, false, b':', 0));
        assert_eq!(lit_ctx(4, true, b'e', 0) - lit_ctx(4, false, b'e', 0), 8);
        for b in 0..=255u8 {
            assert_eq!(
                LIT_CLASS_TABLE[b as usize],
                lit_class(b),
                "table diverges at {b}"
            );
        }
    }

    #[test]
    fn lit_ctx_legacy_freezes_the_byte_top_bit_mapping() {
        assert_eq!(lit_ctx_legacy(1, true, 0x00, 0x00), 1);
        assert_eq!(lit_ctx_legacy(3, false, 0x40, 0x00), 1);
        assert_eq!(lit_ctx_legacy(4, false, b'e', 0x00), 3);
        assert_eq!(lit_ctx_legacy(4, true, b'e', 0x00), 3 | 8);
        assert_ne!(
            lit_ctx(4, false, b'9', 0),
            lit_ctx_legacy(4, false, b'9', 0),
            "v4 partition identical to legacy at a class boundary?"
        );
    }

    #[test]
    fn lit_ctx_order2_uses_two_bytes_and_stays_in_range() {
        assert_eq!(lit_ctx(6, false, 0x00, 0x00), 0);
        assert_eq!(lit_ctx(6, true, 0x00, 0x00), 1);
        assert_eq!(lit_ctx(6, false, 0xE0, 0x00), 56);
        assert_eq!(lit_ctx(6, false, 0x00, 0xC0), 6);
        assert_eq!(lit_ctx(6, true, 0xFF, 0xFF), 63);
        assert_eq!(lit_ctx(8, true, 0xFF, 0xFF), 255);
        for bits in 5..=8u32 {
            for (b1, b2) in [(0u8, 0u8), (0xFF, 0x00), (0x00, 0xFF), (0xA5, 0x5A)] {
                for was in [false, true] {
                    let c = lit_ctx(bits, was, b1, b2);
                    assert!(c < (1usize << bits), "ctx {c} out of range for bits {bits}");
                }
            }
        }
    }

    #[test]
    fn reps_move_to_front_without_pushing() {
        let mut r = Reps::new();
        assert_eq!(r.v, [1, 4, 8, 16]);
        r.update(100);
        assert_eq!(r.v, [100, 1, 4, 8]);
        r.move_to_front(2);
        assert_eq!(r.v, [4, 100, 1, 8]);
        r.move_to_front(0);
        assert_eq!(r.v, [4, 100, 1, 8]);
    }

    #[test]
    fn round_trip_empty() {
        round_trip(b"", Mode::Fast);
        round_trip(b"", Mode::Neutron);
    }

    #[test]
    fn round_trip_tiny() {
        round_trip(b"a", Mode::Fast);
        round_trip(b"ab", Mode::Balanced);
        round_trip(b"abcd", Mode::Neutron);
    }

    #[test]
    fn round_trip_short_repeats() {
        for data in [
            b"aaaa".to_vec(),
            b"aaaaaaa".to_vec(),
            b"abababababab".to_vec(),
            b"abcabcabcabcabc".to_vec(),
        ] {
            round_trip(&data, Mode::Fast);
            round_trip(&data, Mode::Neutron);
        }
    }

    #[test]
    fn round_trip_text_all_modes() {
        let t = sample_text();
        for m in Mode::ALL {
            round_trip(&t, m);
        }
    }

    #[test]
    fn round_trip_incompressible() {
        let mut x: u32 = 0xdeadbeef;
        let data: Vec<u8> = (0..100_000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        for m in Mode::ALL {
            round_trip(&data, m);
        }
    }

    #[test]
    fn round_trip_with_dictionary() {
        let dict = Dictionary::builtin(crate::dict::DICT_TEXT);
        let data = sample_text();
        let p = GenericTextBinaryPipeline::new(0);
        let r = p
            .compress_chunk(&data, &dict, Mode::Balanced, data.len())
            .unwrap();
        let (back, _) = p.decompress_chunk(&r.payload, &dict).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn numbers_prefilter_fires_only_on_digit_dense_runs() {
        use crate::pipeline::ContentPipeline;
        let p = GenericTextBinaryPipeline::new(0);
        let mut lined = Vec::new();
        for i in 1..2000 {
            lined.extend_from_slice(format!("line {i}: the quick brown fox\n").as_bytes());
        }
        let lined_cands = p.prefilter_candidates(&lined);
        assert!(
            lined_cands
                .iter()
                .any(|f| matches!(f, Filter::Transpose { width, stride, .. } if (2..=32).contains(width) && *stride >= 2)),
            "line-numbered text must offer Transpose, got {lined_cands:?}"
        );
        let mut ragged = Vec::new();
        for i in 1..2000 {
            let n = (i * 7919) % 100000;
            ragged.extend_from_slice(format!("record-{n}-x\n").as_bytes());
            ragged.extend_from_slice(format!("rec{n}: {}\n", "y".repeat(i % 37)).as_bytes());
        }
        let ragged_cands = p.prefilter_candidates(&ragged);
        assert!(
            ragged_cands
                .iter()
                .any(|f| matches!(f, Filter::Numbers(w) if (2..=32).contains(w))),
            "ragged digit data must offer Numbers, got {ragged_cands:?}"
        );
        let mut x: u32 = 12345;
        let random: Vec<u8> = (0..70000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        assert!(
            !p.prefilter_candidates(&random)
                .iter()
                .any(|f| matches!(f, Filter::Numbers(_))),
            "random must not trigger numbers"
        );
        let prose = b"The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs. ".repeat(2000);
        let prose_cands = p.prefilter_candidates(&prose);
        assert!(
            !prose_cands
                .iter()
                .any(|f| matches!(f, Filter::Numbers(_) | Filter::Transpose { .. })),
            "digit-free prose must not trigger numbers: {prose_cands:?}"
        );
        assert!(p.prefilter_candidates(&[]).is_empty());
    }

    #[test]
    fn chunk_round_trips_with_numbers_filter() {
        let mut lined = Vec::new();
        for i in 1..3000 {
            lined.extend_from_slice(format!("line {i}: the quick brown fox jumps\n").as_bytes());
        }
        let dict = Dictionary::default();
        for mode in [Mode::Fast, Mode::Balanced, Mode::Neutron] {
            let p = GenericTextBinaryPipeline::new(0);
            let f = Filter::Numbers(8);
            let r = p
                .compress_chunk_with(&lined, &dict, mode, lined.len(), f)
                .unwrap();
            let (back, _) = p.decompress_chunk(&r.payload, &dict).unwrap();
            assert_eq!(back, lined, "{mode:?} numbers-filter round trip diverged");
        }
    }

    #[test]
    fn chunk_round_trips_with_transpose_filter() {
        let mut lined = Vec::new();
        for i in 1..3000 {
            lined.extend_from_slice(format!("line {i}: the quick brown fox jumps\n").as_bytes());
        }
        let dict = Dictionary::default();
        for mode in [Mode::Fast, Mode::Balanced, Mode::Neutron] {
            let p = GenericTextBinaryPipeline::new(0);
            let f = Filter::Transpose {
                width: 8,
                stride: 64,
                head: 0,
                padded: std::sync::Arc::new(Vec::new()),
            };
            let r = p
                .compress_chunk_with(&lined, &dict, mode, lined.len(), f)
                .unwrap();
            let (back, _) = p.decompress_chunk(&r.payload, &dict).unwrap();
            assert_eq!(back, lined, "{mode:?} transpose-filter round trip diverged");
        }
    }

    #[test]
    fn transpose_gate_picks_uniform_lines() {
        use crate::pipeline::ContentPipeline;
        let p = GenericTextBinaryPipeline::new(0);
        let mut lined = Vec::new();
        for i in 1..2000 {
            lined.extend_from_slice(format!("line {i}: the quick brown fox\n").as_bytes());
        }
        let lined_cands = p.prefilter_candidates(&lined);
        assert!(
            lined_cands.iter().any(|f| matches!(f, Filter::Transpose { ref width, ref stride, ref head, .. } if (2..=32).contains(width) && *stride >= 2 && *stride <= crate::filters::MAX_TRANSPOSE_STRIDE as u32 && *head < *stride)),
            "uniform lines must offer Transpose, got {lined_cands:?}"
        );
    }

    #[test]
    fn dictionary_matches_fire_and_pay() {
        let dict = Dictionary::builtin(crate::dict::DICT_TEXT);
        assert!(dict.payload.len() >= 32768);
        let data = dict.payload[..32768].to_vec();
        let p = GenericTextBinaryPipeline::new(0);
        let empty = Dictionary::default();
        let r_plain = p
            .compress_chunk(&data, &empty, Mode::Balanced, data.len())
            .unwrap();
        let r_dict = p
            .compress_chunk(&data, &dict, Mode::Balanced, data.len())
            .unwrap();
        let (back, _) = p.decompress_chunk(&r_dict.payload, &dict).unwrap();
        assert_eq!(back, data);
        assert!(
            r_dict.payload.len() * 2 < r_plain.payload.len(),
            "dict should at least halve this input: with={} without={}",
            r_dict.payload.len(),
            r_plain.payload.len()
        );
    }

    #[test]
    fn future_chunk_version_fails_loudly() {
        let data = sample_text();
        let p = GenericTextBinaryPipeline::new(0);
        let r = p
            .compress_chunk(&data, &Dictionary::default(), Mode::Balanced, data.len())
            .unwrap();
        let mut bad = r.payload.clone();
        bad[1] = CHUNK_VERSION_EXT + 1;
        assert!(p.decompress_chunk(&bad, &Dictionary::default()).is_err());
    }

    #[test]
    fn mismatched_dictionary_is_rejected_not_silently_wrong() {
        let a = Dictionary::builtin(crate::dict::DICT_TEXT);
        let b = Dictionary::builtin(crate::dict::DICT_PROSE);
        let data = sample_text();
        let p = GenericTextBinaryPipeline::new(0);
        let r = p
            .compress_chunk(&data, &a, Mode::Balanced, data.len())
            .unwrap();
        if let Ok((out, _)) = p.decompress_chunk(&r.payload, &b) {
            assert_ne!(
                out, data,
                "decoded to the input despite the wrong dictionary"
            )
        }
    }

    #[test]
    fn raw_store_fallback_keps_incompressible_data_small() {
        let mut x: u32 = 7;
        let data: Vec<u8> = (0..50_000)
            .map(|_| {
                x = x.wrapping_mul(1103515245).wrapping_add(12345);
                (x >> 16) as u8
            })
            .collect();
        let p = GenericTextBinaryPipeline::new(0);
        let r = p
            .compress_chunk(&data, &Dictionary::default(), Mode::Fast, data.len())
            .unwrap();
        assert!(r.stats.stored_raw, "expected the raw store fallback");
        assert!(r.payload.len() <= data.len() + 2);
    }

    #[test]
    fn compression_actually_compresses_text() {
        let t = sample_text();
        let p = GenericTextBinaryPipeline::new(0);
        for m in Mode::ALL {
            let r = p
                .compress_chunk(&t, &Dictionary::default(), m, t.len())
                .unwrap();
            let ratio = t.len() as f64 / r.payload.len() as f64;
            let threshold = if m == Mode::Neutron { 2.5 } else { 4.0 };
            assert!(
                ratio > threshold,
                "{:?} only reached {ratio:.2}x on repetitive text",
                m
            );
        }
    }

    #[test]
    fn corrupt_chunks_never_panic() {
        let t = sample_text();
        let p = GenericTextBinaryPipeline::new(0);
        let r = p
            .compress_chunk(&t, &Dictionary::default(), Mode::Balanced, t.len())
            .unwrap();
        for i in 0..r.payload.len().min(400) {
            let mut c = r.payload.clone();
            c[i] ^= 0x40;
            let _ = p.decompress_chunk(&c, &Dictionary::default());
        }
        for cut in 0..r.payload.len().min(200) {
            let _ = p.decompress_chunk(&r.payload[..cut], &Dictionary::default());
        }
    }
}
