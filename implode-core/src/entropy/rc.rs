//! Adaptive binary range coder (LZMA-style) + a bit-tree literal model.
//!
//! This is the coder that lets xz beat static models on text: literals are coded
//! **bit-by-bit** under context-indexed **adaptive** probabilities, so the model sharpens
//! as the chunk is coded and no per-chunk tables are transmitted at all. It is offered as
//! an alternative to the static rANS/Huffman literal coder, chosen per chunk by size.
//!
//! Range coder constants match the LZMA reference (`kNumBitModelTotalBits = 11`,
//! `kNumMoveBits = 5`, `kTopValue = 1 << 24`).

/// Total for a binary probability model.
pub const PROB_BITS: u32 = 11;
/// `1 << PROB_BITS`.
pub const PROB_TOTAL: u32 = 1 << PROB_BITS;
/// Legacy adaptation rate (chunk versions 1–21).
pub const MOVE_BITS: u32 = 5;
/// Faster adaptation rate for chunk versions 22+.
pub const MOVE_BITS_FAST: u32 = 4;
/// Range-coder top value.
const TOP: u32 = 1 << 24;

/// Binary range encoder.
#[derive(Debug, Clone)]
pub struct RangeEncoder {
    low: u64,
    range: u32,
    cache: u8,
    cache_size: u64,
    out: Vec<u8>,
}

impl Default for RangeEncoder {
    fn default() -> Self {
        RangeEncoder {
            low: 0,
            range: 0xFFFF_FFFF,
            cache: 0,
            cache_size: 1,
            out: Vec::new(),
        }
    }
}

impl RangeEncoder {
    /// A fresh encoder.
    pub fn new() -> Self {
        Self::default()
    }

    fn shift_low(&mut self) {
        if (self.low as u32) < 0xFF00_0000 || (self.low >> 32) != 0 {
            let carry = (self.low >> 32) as u8;
            let mut temp = self.cache;
            loop {
                self.out.push(temp.wrapping_add(carry));
                temp = 0xFF;
                self.cache_size -= 1;
                if self.cache_size == 0 {
                    break;
                }
            }
            self.cache = ((self.low as u32) >> 24) as u8;
        }
        self.cache_size += 1;
        self.low = ((self.low as u32) << 8) as u64;
    }

    /// Encode one bit under `prob`, updating `prob` at the legacy rate.
    #[inline]
    pub fn encode_bit(&mut self, prob: &mut u16, bit: u32) {
        self.encode_bit_mv(prob, bit, MOVE_BITS);
    }

    /// Encode one bit under `prob`, updating it at `move_bits`.
    #[inline]
    pub fn encode_bit_mv(&mut self, prob: &mut u16, bit: u32, move_bits: u32) {
        let bound = (self.range >> PROB_BITS) * (*prob as u32);
        if bit == 0 {
            self.range = bound;
            *prob += ((PROB_TOTAL as u16) - *prob) >> move_bits;
        } else {
            self.low += bound as u64;
            self.range -= bound;
            *prob -= *prob >> move_bits;
        }
        while self.range < TOP {
            self.range <<= 8;
            self.shift_low();
        }
    }

    /// Encode one bit under an **external** probability `p` (not updated here). Used by the
    /// mixed-order literal model, which combines several model probabilities itself.
    #[inline]
    pub fn encode_bit_raw(&mut self, p: u16, bit: u32) {
        let bound = (self.range >> PROB_BITS) * (p as u32);
        if bit == 0 {
            self.range = bound;
        } else {
            self.low += bound as u64;
            self.range -= bound;
        }
        while self.range < TOP {
            self.range <<= 8;
            self.shift_low();
        }
    }

    /// Encode one bit under an external `p` = P(0) in `1 << pbits` (not updated here).
    #[inline(always)]
    pub fn encode_bit_p(&mut self, p: u32, pbits: u32, bit: u32) {
        let bound = (self.range >> pbits) * p;
        if bit == 0 {
            self.range = bound;
        } else {
            self.low += bound as u64;
            self.range -= bound;
        }
        while self.range < TOP {
            self.range <<= 8;
            self.shift_low();
        }
    }

    /// Flush and return the payload.
    pub fn finish(mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift_low();
        }
        self.out
    }
}

/// Binary range decoder (inverse of [`RangeEncoder`]).
#[derive(Debug, Clone)]
pub struct RangeDecoder<'a> {
    range: u32,
    code: u32,
    data: &'a [u8],
    pos: usize,
}

impl<'a> RangeDecoder<'a> {
    /// Wrap a payload. The first byte is ignored (LZMA convention); the next four seed the
    /// code. Missing bytes read as zero so corrupt input cannot panic.
    pub fn new(data: &'a [u8]) -> RangeDecoder<'a> {
        let mut pos = 1;
        let mut code: u32 = 0;
        for _ in 0..4 {
            code = (code << 8) | data.get(pos).copied().unwrap_or(0) as u32;
            pos += 1;
        }
        RangeDecoder {
            range: 0xFFFF_FFFF,
            code,
            data,
            pos,
        }
    }

    #[inline]
    fn next_byte(&mut self) -> u32 {
        let b = self.data.get(self.pos).copied().unwrap_or(0) as u32;
        self.pos += 1;
        b
    }

    /// Decode one bit under an external probability `p` (not updated here).
    ///
    /// Branchless selection: literal bits are close to 50/50, so the `code < bound`
    /// branch was the most mispredicted branch in the decoder. The arithmetic is exactly
    /// the same as the branchy form, so the decoded bytes are unchanged.
    #[inline(always)]
    pub fn decode_bit_raw(&mut self, p: u16) -> u32 {
        let bound = (self.range >> PROB_BITS) * (p as u32);
        let bit = (self.code >= bound) as u32;
        let mask = 0u32.wrapping_sub(bit);
        self.code -= bound & mask;
        self.range = (bound & !mask) | ((self.range - bound) & mask);
        if self.range < TOP {
            self.range <<= 8;
            self.code = (self.code << 8) | self.next_byte();
        }
        bit
    }

    /// Decode one bit under an external `p` = P(0) in `1 << pbits` (not updated here).
    #[inline(always)]
    pub fn decode_bit_p(&mut self, p: u32, pbits: u32) -> u32 {
        let bound = (self.range >> pbits) * p;
        let bit = (self.code >= bound) as u32;
        let mask = 0u32.wrapping_sub(bit);
        self.code -= bound & mask;
        self.range = (bound & !mask) | ((self.range - bound) & mask);
        // `p` may be as extreme as 1/4096, so one byte of renormalization is not enough.
        while self.range < TOP {
            self.range <<= 8;
            self.code = (self.code << 8) | self.next_byte();
        }
        bit
    }

    /// Decode one bit under `prob` at the legacy rate.
    #[inline]
    pub fn decode_bit(&mut self, prob: &mut u16) -> u32 {
        self.decode_bit_mv(prob, MOVE_BITS)
    }

    /// Decode one bit under `prob`, updating it at `move_bits`.
    #[inline(always)]
    pub fn decode_bit_mv(&mut self, prob: &mut u16, move_bits: u32) -> u32 {
        let bound = (self.range >> PROB_BITS) * (*prob as u32);
        let bit = (self.code >= bound) as u32;
        let mask = 0u32.wrapping_sub(bit);
        self.code -= bound & mask;
        self.range = (bound & !mask) | ((self.range - bound) & mask);
        let p = *prob as u32;
        let up = p + ((PROB_TOTAL - p) >> move_bits);
        let down = p - (p >> move_bits);
        *prob = (((up & !mask) | (down & mask)) & 0xFFFF) as u16;
        if self.range < TOP {
            self.range <<= 8;
            self.code = (self.code << 8) | self.next_byte();
        }
        bit
    }
}

/// Two-model mixed-order literal coder: blends a class-based context model and an
/// exact-previous-byte context model per bit (simple linear average), updating both.
/// Both models share the same bit-tree *shape* (including the matched-literal nodes), so
/// their node indices line up and only the probabilities are combined.
#[derive(Debug, Clone)]
pub struct MixedLitModel {
    m1: Vec<u16>,
    m2: Vec<u16>,
    move_bits: u32,
}

impl MixedLitModel {
    /// `c1`/`c2` are the two context counts.
    pub fn new(c1: usize, c2: usize) -> MixedLitModel {
        Self::new_with_move(c1, c2, MOVE_BITS)
    }

    /// A fresh model adapting at `move_bits`.
    pub fn new_with_move(c1: usize, c2: usize, move_bits: u32) -> MixedLitModel {
        MixedLitModel {
            m1: vec![PROB_TOTAL as u16 / 2; c1 * 0x300],
            m2: vec![PROB_TOTAL as u16 / 2; c2 * 0x300],
            move_bits,
        }
    }

    #[inline(always)]
    fn update(prob: &mut u16, bit: u32, move_bits: u32) {
        let p = *prob as u32;
        let up = p + ((PROB_TOTAL - p) >> move_bits);
        let down = p - (p >> move_bits);
        let mask = 0u32.wrapping_sub(bit);
        *prob = (((up & !mask) | (down & mask)) & 0xFFFF) as u16;
    }

    /// Code `byte` under the two contexts.
    pub fn encode(
        &mut self,
        rc: &mut RangeEncoder,
        ctx1: usize,
        ctx2: usize,
        byte: u8,
        matched: Option<u8>,
    ) {
        let b1 = ctx1 * 0x300;
        let b2 = ctx2 * 0x300;
        let move_bits = self.move_bits;
        let mut symbol = 1usize;
        let mut b = byte;
        let step =
            |idx: usize, bit: u32, m1: &mut Vec<u16>, m2: &mut Vec<u16>, rc: &mut RangeEncoder| {
                let p = ((m1[b1 + idx] as u32 + m2[b2 + idx] as u32) / 2) as u16;
                rc.encode_bit_raw(p, bit);
                Self::update(&mut m1[b1 + idx], bit, move_bits);
                Self::update(&mut m2[b2 + idx], bit, move_bits);
            };
        if let Some(mb) = matched {
            let mut match_byte = mb;
            loop {
                let match_bit = (match_byte >> 7) & 1;
                match_byte <<= 1;
                let bit = (b >> 7) & 1;
                b <<= 1;
                step(
                    ((1 + match_bit as usize) << 8) + symbol,
                    bit as u32,
                    &mut self.m1,
                    &mut self.m2,
                    rc,
                );
                symbol = (symbol << 1) | bit as usize;
                if match_bit != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = (b >> 7) & 1;
            b <<= 1;
            step(symbol, bit as u32, &mut self.m1, &mut self.m2, rc);
            symbol = (symbol << 1) | bit as usize;
        }
    }

    /// Decode one byte under the two contexts.
    #[inline(always)]
    pub fn decode(
        &mut self,
        rc: &mut RangeDecoder,
        ctx1: usize,
        ctx2: usize,
        matched: Option<u8>,
    ) -> u8 {
        let b1 = ctx1 * 0x300;
        let b2 = ctx2 * 0x300;
        let Self { m1, m2, move_bits } = self;
        let mut symbol = 1usize;
        macro_rules! step {
            ($idx:expr) => {{
                let idx = $idx;
                // SAFETY: same invariant as MixedLitModel3::decode.
                let p = ((unsafe { *m1.get_unchecked(b1 + idx) } as u32
                    + unsafe { *m2.get_unchecked(b2 + idx) } as u32)
                    / 2) as u16;
                let bit = rc.decode_bit_raw(p);
                Self::update(unsafe { m1.get_unchecked_mut(b1 + idx) }, bit, *move_bits);
                Self::update(unsafe { m2.get_unchecked_mut(b2 + idx) }, bit, *move_bits);
                bit
            }};
        }
        if let Some(mb) = matched {
            let mut match_byte = mb;
            loop {
                let match_bit = (match_byte >> 7) & 1;
                match_byte <<= 1;
                let bit = step!(((1 + match_bit as usize) << 8) + symbol);
                symbol = (symbol << 1) | bit as usize;
                if match_bit as u32 != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = step!(symbol);
            symbol = (symbol << 1) | bit as usize;
        }
        (symbol & 0xFF) as u8
    }
}

/// Adaptive bit-tree model over `n_ctx` literal contexts.
///
/// Each context has `0x300` nodes: `0..0x100` for plain literals, and `0x100`/`0x200`
/// for the LZMA "matched literal" case (the high bits match the byte the pending match
/// would have produced), which is where most of the text gain comes from.
#[derive(Debug, Clone)]
pub struct LitModel {
    probs: Vec<u16>,
    n_ctx: usize,
    move_bits: u32,
}

impl LitModel {
    /// A fresh model, every node at p=0.5.
    pub fn new(n_ctx: usize) -> LitModel {
        Self::new_with_move(n_ctx, MOVE_BITS)
    }

    /// A fresh model adapting at `move_bits`.
    pub fn new_with_move(n_ctx: usize, move_bits: u32) -> LitModel {
        LitModel {
            probs: vec![PROB_TOTAL as u16 / 2; n_ctx * 0x300],
            n_ctx,
            move_bits,
        }
    }

    /// Context count.
    pub fn n_ctx(&self) -> usize {
        self.n_ctx
    }

    /// Code the 8 bits of `byte` (MSB first) under context `ctx`. `matched` is the byte
    /// the pending match predicts, when one is available.
    #[inline]
    pub fn encode(&mut self, rc: &mut RangeEncoder, ctx: usize, byte: u8, matched: Option<u8>) {
        let base = ctx * 0x300;
        let mut symbol = 1usize;
        let mut b = byte;
        if let Some(mb) = matched {
            let mut match_byte = mb;
            loop {
                let match_bit = (match_byte >> 7) & 1;
                match_byte <<= 1;
                let bit = (b >> 7) & 1;
                b <<= 1;
                let idx = base + ((1 + match_bit as usize) << 8) + symbol;
                rc.encode_bit_mv(&mut self.probs[idx], bit as u32, self.move_bits);
                symbol = (symbol << 1) | bit as usize;
                if match_bit != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = (b >> 7) & 1;
            b <<= 1;
            rc.encode_bit_mv(&mut self.probs[base + symbol], bit as u32, self.move_bits);
            symbol = (symbol << 1) | bit as usize;
        }
    }

    /// Decode one byte under context `ctx`.
    #[inline]
    pub fn decode(&mut self, rc: &mut RangeDecoder, ctx: usize, matched: Option<u8>) -> u8 {
        let base = ctx * 0x300;
        let mut symbol = 1usize;
        if let Some(mb) = matched {
            let mut match_byte = mb;
            loop {
                let match_bit = (match_byte >> 7) & 1;
                match_byte <<= 1;
                let idx = base + ((1 + match_bit as usize) << 8) + symbol;
                let bit = rc.decode_bit_mv(&mut self.probs[idx], self.move_bits);
                symbol = (symbol << 1) | bit as usize;
                if match_bit as u32 != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = rc.decode_bit_mv(&mut self.probs[base + symbol], self.move_bits);
            symbol = (symbol << 1) | bit as usize;
        }
        (symbol & 0xFF) as u8
    }
}

/// Adaptive bit-tree model over `n_ctx` contexts, for symbols of up to `tree_bits` bits
/// (`1 << tree_bits` nodes per context). Used for the offset and length code streams,
/// which have no matched-literal subtlety — just a plain adaptive tree with no tables.
#[derive(Debug, Clone)]
pub struct BitTreeModel {
    probs: Vec<u16>,
    n_ctx: usize,
    tree_bits: u32,
    move_bits: u32,
}

impl BitTreeModel {
    /// A fresh model over `n_ctx` contexts, each a `tree_bits`-bit tree.
    pub fn new(n_ctx: usize, tree_bits: u32) -> BitTreeModel {
        Self::new_with_move(n_ctx, tree_bits, MOVE_BITS)
    }

    /// A fresh model adapting at `move_bits`.
    pub fn new_with_move(n_ctx: usize, tree_bits: u32, move_bits: u32) -> BitTreeModel {
        let size = 1usize << tree_bits;
        BitTreeModel {
            probs: vec![PROB_TOTAL as u16 / 2; n_ctx * size],
            n_ctx,
            tree_bits,
            move_bits,
        }
    }

    /// Context count.
    pub fn n_ctx(&self) -> usize {
        self.n_ctx
    }

    /// Code `sym` under context `ctx`.
    #[inline]
    pub fn encode(&mut self, rc: &mut RangeEncoder, ctx: usize, sym: usize) {
        let base = ctx << self.tree_bits;
        let mut node = 1usize;
        for i in (0..self.tree_bits).rev() {
            let bit = ((sym >> i) & 1) as u32;
            rc.encode_bit_mv(&mut self.probs[base + node], bit, self.move_bits);
            node = (node << 1) | bit as usize;
        }
    }

    /// Decode one symbol under context `ctx`.
    #[inline]
    pub fn decode(&mut self, rc: &mut RangeDecoder, ctx: usize) -> usize {
        let base = ctx << self.tree_bits;
        let mut node = 1usize;
        for _ in 0..self.tree_bits {
            let bit = rc.decode_bit_mv(&mut self.probs[base + node], self.move_bits);
            node = (node << 1) | bit as usize;
        }
        node - (1usize << self.tree_bits)
    }
}

/// One literal for [`MixedLitModel3::encode_block`]: its three model contexts, the
/// byte, and the matched-literal prediction (`None` when no match precedes it).
#[derive(Debug, Clone, Copy)]
pub struct Lit3 {
    pub ctx1: u16,
    pub ctx2: u16,
    pub ctx3: u16,
    pub byte: u8,
    pub matched: Option<u8>,
}

/// Three-model mixed-order literal coder (class + exact + order-2 contexts), blended by a
/// simple average per bit. Same bit-tree shape as [`MixedLitModel`].
#[derive(Debug, Clone)]
pub struct MixedLitModel3 {
    m1: Vec<u16>,
    m2: Vec<u16>,
    m3: Vec<u16>,
    move_bits: u32,
}

impl MixedLitModel3 {
    /// Context counts for the three models.
    pub fn new(c1: usize, c2: usize, c3: usize) -> MixedLitModel3 {
        Self::new_with_move(c1, c2, c3, MOVE_BITS)
    }

    /// A fresh model adapting at `move_bits`.
    pub fn new_with_move(c1: usize, c2: usize, c3: usize, move_bits: u32) -> MixedLitModel3 {
        MixedLitModel3 {
            m1: vec![PROB_TOTAL as u16 / 2; c1 * 0x300],
            m2: vec![PROB_TOTAL as u16 / 2; c2 * 0x300],
            m3: vec![PROB_TOTAL as u16 / 2; c3 * 0x300],
            move_bits,
        }
    }

    #[inline(always)]
    fn bump(prob: &mut u16, bit: u32, move_bits: u32) {
        let p = *prob as u32;
        let up = p + ((PROB_TOTAL - p) >> move_bits);
        let down = p - (p >> move_bits);
        let mask = 0u32.wrapping_sub(bit);
        *prob = (((up & !mask) | (down & mask)) & 0xFFFF) as u16;
    }

    /// Code `byte` under the three contexts.
    pub fn encode(
        &mut self,
        rc: &mut RangeEncoder,
        ctx1: usize,
        ctx2: usize,
        ctx3: usize,
        byte: u8,
        matched: Option<u8>,
    ) {
        let (o1, o2, o3) = (ctx1 * 0x300, ctx2 * 0x300, ctx3 * 0x300);
        let mut symbol = 1usize;
        let mut b = byte;
        macro_rules! step {
            ($idx:expr, $bit:expr) => {{
                let idx = $idx;
                let bit = $bit as u32;
                let p = ((self.m1[o1 + idx] as u32
                    + self.m2[o2 + idx] as u32
                    + self.m3[o3 + idx] as u32)
                    / 3) as u16;
                rc.encode_bit_raw(p, bit);
                Self::bump(&mut self.m1[o1 + idx], bit, self.move_bits);
                Self::bump(&mut self.m2[o2 + idx], bit, self.move_bits);
                Self::bump(&mut self.m3[o3 + idx], bit, self.move_bits);
            }};
        }
        if let Some(mb) = matched {
            let mut match_byte = mb;
            loop {
                let match_bit = (match_byte >> 7) & 1;
                match_byte <<= 1;
                let bit = (b >> 7) & 1;
                b <<= 1;
                step!(((1 + match_bit as usize) << 8) + symbol, bit);
                symbol = (symbol << 1) | bit as usize;
                if match_bit != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = (b >> 7) & 1;
            b <<= 1;
            step!(symbol, bit);
            symbol = (symbol << 1) | bit as usize;
        }
    }

    /// Code a whole run of literals; byte-identical to calling [`MixedLitModel3::encode`]
    /// on a fresh [`RangeEncoder`] for each literal in order and then `finish`.
    ///
    /// Why it is faster than the per-literal path (measured on 11.2 M literals of
    /// edgehtml.dll, `examples/lit3_bench.rs`: 76 -> 57 ns per literal):
    /// - the coder state lives in locals for the whole run instead of a struct;
    /// - `move_bits` is a const generic, so the adaptation shifts take immediates and
    ///   the shift count no longer pins `cl` (a variable count spilled the loop's state
    ///   to the stack every bit);
    /// - each bit's tree node is computed from the byte, `(1 << k) | (byte >> (8 - k))`,
    ///   instead of carried from the previous bit, so the eight table loads are
    ///   independent and only the range arithmetic is serial.
    pub fn encode_block(&mut self, lits: impl IntoIterator<Item = Lit3>) -> Vec<u8> {
        let lits = lits.into_iter();
        match self.move_bits {
            4 => self.encode_block_mv::<4>(lits),
            5 => self.encode_block_mv::<5>(lits),
            _ => {
                let mut rc = RangeEncoder::new();
                for l in lits {
                    self.encode(
                        &mut rc,
                        l.ctx1 as usize,
                        l.ctx2 as usize,
                        l.ctx3 as usize,
                        l.byte,
                        l.matched,
                    );
                }
                rc.finish()
            }
        }
    }

    fn encode_block_mv<const MV: u32>(&mut self, lits: impl Iterator<Item = Lit3>) -> Vec<u8> {
        debug_assert_eq!(MV, self.move_bits);
        let mut low: u64 = 0;
        let mut range: u32 = 0xFFFF_FFFF;
        let mut cache: u8 = 0;
        let mut cache_size: u64 = 1;
        // Adaptive literals land well under one byte each; this avoids regrowth.
        let mut out: Vec<u8> = Vec::with_capacity(lits.size_hint().0 + 16);

        #[inline(always)]
        fn shift_low(low: &mut u64, cache: &mut u8, cache_size: &mut u64, out: &mut Vec<u8>) {
            if (*low as u32) < 0xFF00_0000 || (*low >> 32) != 0 {
                let carry = (*low >> 32) as u8;
                let mut temp = *cache;
                loop {
                    out.push(temp.wrapping_add(carry));
                    temp = 0xFF;
                    *cache_size -= 1;
                    if *cache_size == 0 {
                        break;
                    }
                }
                *cache = ((*low as u32) >> 24) as u8;
            }
            *cache_size += 1;
            *low = ((*low as u32) << 8) as u64;
        }

        #[inline(always)]
        fn bump<const MV: u32>(prob: &mut u16, bit: u32) {
            let p = *prob as u32;
            let up = p + ((PROB_TOTAL - p) >> MV);
            let down = p - (p >> MV);
            *prob = if bit == 0 { up } else { down } as u16;
        }

        for l in lits {
            let (o1, o2, o3) = (
                l.ctx1 as usize * 0x300,
                l.ctx2 as usize * 0x300,
                l.ctx3 as usize * 0x300,
            );
            let r1: &mut [u16; 0x300] = (&mut self.m1[o1..o1 + 0x300]).try_into().unwrap();
            let r2: &mut [u16; 0x300] = (&mut self.m2[o2..o2 + 0x300]).try_into().unwrap();
            let r3: &mut [u16; 0x300] = (&mut self.m3[o3..o3 + 0x300]).try_into().unwrap();
            let b = l.byte as usize;
            macro_rules! step {
                ($idx:expr, $bit:expr) => {{
                    let idx: usize = $idx;
                    let bit: u32 = $bit;
                    let p = ((r1[idx] as u32 + r2[idx] as u32 + r3[idx] as u32) / 3) as u16;
                    let bound = (range >> PROB_BITS) * (p as u32);
                    if bit == 0 {
                        range = bound;
                    } else {
                        low += bound as u64;
                        range -= bound;
                    }
                    bump::<MV>(&mut r1[idx], bit);
                    bump::<MV>(&mut r2[idx], bit);
                    bump::<MV>(&mut r3[idx], bit);
                    while range < TOP {
                        range <<= 8;
                        shift_low(&mut low, &mut cache, &mut cache_size, &mut out);
                    }
                }};
            }
            let mut symbol = 1usize;
            let mut b = b as u8;
            if let Some(mb) = l.matched {
                let mut match_byte = mb;
                loop {
                    let match_bit = (match_byte >> 7) & 1;
                    match_byte <<= 1;
                    let bit = (b >> 7) & 1;
                    b <<= 1;
                    step!(((1 + match_bit as usize) << 8) + symbol, bit as u32);
                    symbol = (symbol << 1) | bit as usize;
                    if match_bit != bit || symbol >= 0x100 {
                        break;
                    }
                }
            }
            while symbol < 0x100 {
                let bit = (b >> 7) & 1;
                b <<= 1;
                step!(symbol, bit as u32);
                symbol = (symbol << 1) | bit as usize;
            }
        }
        for _ in 0..5 {
            shift_low(&mut low, &mut cache, &mut cache_size, &mut out);
        }
        out
    }

    /// Decode one byte under the three contexts.
    ///
    /// The bounds checks are removed with `get_unchecked`: the context counts and the
    /// 0x300-node stride are fixed by the constructor, and every context is derived from
    /// one byte plus a flag (never from the compressed payload's declared sizes). This is
    /// the hottest loop in the decoder and it is called once per literal.
    #[inline(always)]
    pub fn decode(
        &mut self,
        rc: &mut RangeDecoder,
        ctx1: usize,
        ctx2: usize,
        ctx3: usize,
        matched: Option<u8>,
    ) -> u8 {
        let (o1, o2, o3) = (ctx1 * 0x300, ctx2 * 0x300, ctx3 * 0x300);
        let Self {
            m1,
            m2,
            m3,
            move_bits,
        } = self;
        let mut symbol = 1usize;
        macro_rules! step {
            ($idx:expr) => {{
                let idx = $idx;
                // SAFETY: `o1 + idx`, `o2 + idx`, `o3 + idx` are all inside their
                // respective models for every context/bit-tree node.
                let p = ((unsafe { *m1.get_unchecked(o1 + idx) } as u32
                    + unsafe { *m2.get_unchecked(o2 + idx) } as u32
                    + unsafe { *m3.get_unchecked(o3 + idx) } as u32)
                    / 3) as u16;
                let bit = rc.decode_bit_raw(p);
                Self::bump(unsafe { m1.get_unchecked_mut(o1 + idx) }, bit, *move_bits);
                Self::bump(unsafe { m2.get_unchecked_mut(o2 + idx) }, bit, *move_bits);
                Self::bump(unsafe { m3.get_unchecked_mut(o3 + idx) }, bit, *move_bits);
                bit
            }};
        }
        if let Some(mb) = matched {
            let mut match_byte = mb;
            loop {
                let match_bit = (match_byte >> 7) & 1;
                match_byte <<= 1;
                let bit = step!(((1 + match_bit as usize) << 8) + symbol);
                symbol = (symbol << 1) | bit as usize;
                if match_bit as u32 != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = step!(symbol);
            symbol = (symbol << 1) | bit as usize;
        }
        (symbol & 0xFF) as u8
    }
}

/// Decode-only three-model literal coder with a cache-friendlier layout.
///
/// [`MixedLitModel3`] stores all 0x300 nodes of one context together. A literal only
/// walks a 255-node binary tree, and most literals use either the plain tree or one of
/// the two matched trees, so the 1.5 KiB context block wastes cache lines on the two
/// tables that literal is not touching. This type keeps the same probability values and
/// exactly the same updates, but stores plain / match-bit-0 / match-bit-1 in three
/// contiguous tables (and makes the plain tables of all contexts contiguous too). The
/// hot working set for ordinary literals drops from 6 MiB to 2 MiB, and the mapping is
/// one-to-one with the encoder's node numbering, so decoded bytes are unchanged.
#[derive(Debug, Clone)]
pub struct SplitLitModel3 {
    m1: SplitTree,
    m2: SplitTree,
    m3: SplitTree,
    /// `update[bit << 11 | p]` is the post-bit probability. Replacing the shift
    /// sequence with one L1 lookup keeps the adaptive update off the critical path.
    update: Vec<u16>,
}

#[derive(Debug, Clone)]
struct SplitTree {
    plain: Vec<u16>,
    m0: Vec<u16>,
    m1: Vec<u16>,
    stride: usize,
}

impl SplitTree {
    fn new(ctxs: usize) -> SplitTree {
        let stride = 0x100;
        let n = ctxs * stride;
        SplitTree {
            plain: vec![PROB_TOTAL as u16 / 2; n],
            m0: vec![PROB_TOTAL as u16 / 2; n],
            m1: vec![PROB_TOTAL as u16 / 2; n],
            stride,
        }
    }
}

impl SplitLitModel3 {
    /// A fresh model over the same context counts as [`MixedLitModel3`].
    pub fn new(c1: usize, c2: usize, c3: usize) -> SplitLitModel3 {
        Self::new_with_move(c1, c2, c3, MOVE_BITS)
    }

    /// A fresh model adapting at `move_bits`.
    pub fn new_with_move(c1: usize, c2: usize, c3: usize, move_bits: u32) -> SplitLitModel3 {
        let mut update = vec![0u16; 2 << PROB_BITS];
        for p in 0..(1usize << PROB_BITS) {
            let p = p as u32;
            update[p as usize] = (p + ((PROB_TOTAL - p) >> move_bits)) as u16;
            update[p as usize + (1 << PROB_BITS)] = (p - (p >> move_bits)) as u16;
        }
        SplitLitModel3 {
            m1: SplitTree::new(c1),
            m2: SplitTree::new(c2),
            m3: SplitTree::new(c3),
            update,
        }
    }

    #[inline(always)]
    fn bump(prob: &mut u16, bit: u32, update: &[u16]) {
        *prob = unsafe { *update.get_unchecked(((bit as usize) << PROB_BITS) | *prob as usize) };
    }

    /// Decode one byte under the three contexts. Bit-exact inverse of
    /// [`MixedLitModel3::encode`].
    #[inline(always)]
    pub fn decode(
        &mut self,
        rc: &mut RangeDecoder,
        ctx1: usize,
        ctx2: usize,
        ctx3: usize,
        matched: Option<u8>,
    ) -> u8 {
        let (o1, o2, o3) = (
            ctx1 * self.m1.stride,
            ctx2 * self.m2.stride,
            ctx3 * self.m3.stride,
        );
        let Self {
            m1, m2, m3, update, ..
        } = self;
        let mut symbol = 1usize;
        macro_rules! step {
            ($table:ident, $idx:expr) => {{
                let idx = $idx;
                // SAFETY: every table is `ctxs * 0x100`; ctx is byte-derived and `idx`
                // is a node index below 0x100.
                let p = ((unsafe { *m1.$table.get_unchecked(o1 + idx) } as u32
                    + unsafe { *m2.$table.get_unchecked(o2 + idx) } as u32
                    + unsafe { *m3.$table.get_unchecked(o3 + idx) } as u32)
                    / 3) as u16;
                let bit = rc.decode_bit_raw(p);
                Self::bump(
                    unsafe { m1.$table.get_unchecked_mut(o1 + idx) },
                    bit,
                    update,
                );
                Self::bump(
                    unsafe { m2.$table.get_unchecked_mut(o2 + idx) },
                    bit,
                    update,
                );
                Self::bump(
                    unsafe { m3.$table.get_unchecked_mut(o3 + idx) },
                    bit,
                    update,
                );
                bit
            }};
        }
        if matched.is_none() {
            // The common case is an eight-bit plain literal, and it is latency-bound:
            // each bit needs the previous bit to pick its tree node. Both children of
            // the current node (`2s`, `2s + 1`) are known before the bit is decoded, so
            // their blended probabilities are loaded and averaged *while* the current
            // bit decodes, and the bit only selects one. That leaves the range step
            // (multiply, compare, select) as the whole serial chain. Children are never
            // the node being updated, so the values read are exactly the ones the
            // sequential order would read: the decoded bytes are unchanged.
            macro_rules! avg {
                ($idx:expr) => {{
                    let idx: usize = $idx;
                    // SAFETY: `idx < 0x100` for every node of the plain tree and each
                    // `plain` table is `ctxs * 0x100`; the contexts are byte-derived.
                    ((unsafe { *m1.plain.get_unchecked(o1 + idx) } as u32
                        + unsafe { *m2.plain.get_unchecked(o2 + idx) } as u32
                        + unsafe { *m3.plain.get_unchecked(o3 + idx) } as u32)
                        / 3) as u16
                }};
            }
            macro_rules! level {
                ($p:ident) => {{
                    let p0 = avg!(symbol << 1);
                    let p1 = avg!((symbol << 1) | 1);
                    let bit = rc.decode_bit_raw($p);
                    Self::bump(
                        unsafe { m1.plain.get_unchecked_mut(o1 + symbol) },
                        bit,
                        update,
                    );
                    Self::bump(
                        unsafe { m2.plain.get_unchecked_mut(o2 + symbol) },
                        bit,
                        update,
                    );
                    Self::bump(
                        unsafe { m3.plain.get_unchecked_mut(o3 + symbol) },
                        bit,
                        update,
                    );
                    symbol = (symbol << 1) | bit as usize;
                    $p = if bit != 0 { p1 } else { p0 };
                }};
            }
            let mut p = avg!(1);
            level!(p);
            level!(p);
            level!(p);
            level!(p);
            level!(p);
            level!(p);
            level!(p);
            // Last level: the children would be past the tree, so no speculation.
            let bit = rc.decode_bit_raw(p);
            Self::bump(
                unsafe { m1.plain.get_unchecked_mut(o1 + symbol) },
                bit,
                update,
            );
            Self::bump(
                unsafe { m2.plain.get_unchecked_mut(o2 + symbol) },
                bit,
                update,
            );
            Self::bump(
                unsafe { m3.plain.get_unchecked_mut(o3 + symbol) },
                bit,
                update,
            );
            symbol = (symbol << 1) | bit as usize;
            return (symbol & 0xFF) as u8;
        }
        if let Some(mb) = matched {
            let mut match_byte = mb;
            loop {
                let match_bit = (match_byte >> 7) & 1;
                match_byte <<= 1;
                let bit = if match_bit == 0 {
                    step!(m0, symbol)
                } else {
                    step!(m1, symbol)
                };
                symbol = (symbol << 1) | bit as usize;
                if match_bit as u32 != bit || symbol >= 0x100 {
                    break;
                }
            }
        }
        while symbol < 0x100 {
            let bit = step!(plain, symbol);
            symbol = (symbol << 1) | bit as usize;
        }
        (symbol & 0xFF) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_coder_round_trips_random_bits() {
        let mut probs = [PROB_TOTAL as u16 / 2; 8];
        let mut bits = Vec::new();
        let mut x: u32 = 0x1234_5678;
        for _ in 0..20_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            bits.push((x >> 31) & 1);
        }
        let mut enc = RangeEncoder::new();
        for (i, &b) in bits.iter().enumerate() {
            enc.encode_bit(&mut probs[(i * 7) % 8], b);
        }
        let payload = enc.finish();
        let mut probs = [PROB_TOTAL as u16 / 2; 8];
        let mut dec = RangeDecoder::new(&payload);
        for (i, &b) in bits.iter().enumerate() {
            assert_eq!(dec.decode_bit(&mut probs[(i * 7) % 8]), b);
        }
    }

    #[test]
    fn range_coder_rate3_round_trips_random_bits() {
        let mut probs = [PROB_TOTAL as u16 / 2; 8];
        let mut bits = Vec::new();
        let mut x: u32 = 0x1234_5678;
        for _ in 0..20_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            bits.push((x >> 31) & 1);
        }
        let mut enc = RangeEncoder::new();
        for (i, &b) in bits.iter().enumerate() {
            enc.encode_bit_mv(&mut probs[(i * 7) % 8], b, 3);
        }
        let payload = enc.finish();
        let mut probs = [PROB_TOTAL as u16 / 2; 8];
        let mut dec = RangeDecoder::new(&payload);
        for (i, &b) in bits.iter().enumerate() {
            assert_eq!(dec.decode_bit_mv(&mut probs[(i * 7) % 8], 3), b);
        }
    }

    #[test]
    fn adaptive_literal_model_round_trips_text_like_data() {
        let n_ctx = 16usize;
        // Skewed byte distribution with context structure.
        let mut data = Vec::new();
        let mut x: u32 = 99;
        let mut prev = 0usize;
        for _ in 0..30_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let ctx = (prev >> 4) & 0xF;
            let b = if (x >> 28) < 10 {
                b'a' + ((x >> 8) % 26) as u8
            } else if (x >> 28) < 14 {
                b' '
            } else {
                (ctx as u8) + b'0'
            };
            data.push(b);
            prev = b as usize;
        }

        let mut enc = RangeEncoder::new();
        let mut em = LitModel::new(n_ctx);
        let mut prev = 0usize;
        for &b in &data {
            let ctx = (prev >> 4) & 0xF;
            em.encode(&mut enc, ctx, b, None);
            prev = b as usize;
        }
        let payload = enc.finish();

        let mut dm = LitModel::new(n_ctx);
        let mut dec = RangeDecoder::new(&payload);
        let mut prev = 0usize;
        for &b in &data {
            let ctx = (prev >> 4) & 0xF;
            assert_eq!(dm.decode(&mut dec, ctx, None), b, "literal mismatch");
            prev = b as usize;
        }

        // Sanity: 30k symbols from a small alphabet should code to well under 3 bytes/sym.
        assert!(
            payload.len() < data.len(),
            "adaptive coder did not compress: {} vs {}",
            payload.len(),
            data.len()
        );
    }

    #[test]
    fn literal_model_rate3_round_trips() {
        let n_ctx = 16usize;
        let mut data = Vec::new();
        let mut x: u32 = 99;
        let mut prev = 0usize;
        for _ in 0..30_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let ctx = (prev >> 4) & 0xF;
            let b = if (x >> 28) < 10 {
                b'a' + ((x >> 8) % 26) as u8
            } else if (x >> 28) < 14 {
                b' '
            } else {
                (ctx as u8) + b'0'
            };
            data.push(b);
            prev = b as usize;
        }
        let mut enc = RangeEncoder::new();
        let mut em = LitModel::new_with_move(n_ctx, 3);
        let mut prev = 0usize;
        for &b in &data {
            let ctx = (prev >> 4) & 0xF;
            em.encode(&mut enc, ctx, b, None);
            prev = b as usize;
        }
        let payload = enc.finish();
        let mut dm = LitModel::new_with_move(n_ctx, 3);
        let mut dec = RangeDecoder::new(&payload);
        let mut prev = 0usize;
        for &b in &data {
            let ctx = (prev >> 4) & 0xF;
            assert_eq!(dm.decode(&mut dec, ctx, None), b);
            prev = b as usize;
        }
    }

    #[test]
    fn bit_tree_model_rate3_round_trips() {
        let n_ctx = 7usize;
        let syms: Vec<usize> = (0..20_000).map(|i| (i * 37 + i / 11) & 0x7F).collect();
        let mut enc = RangeEncoder::new();
        let mut em = BitTreeModel::new_with_move(n_ctx, 7, 3);
        for (i, &s) in syms.iter().enumerate() {
            em.encode(&mut enc, (i * 3) % n_ctx, s);
        }
        let payload = enc.finish();
        let mut dm = BitTreeModel::new_with_move(n_ctx, 7, 3);
        let mut dec = RangeDecoder::new(&payload);
        for (i, &s) in syms.iter().enumerate() {
            assert_eq!(dm.decode(&mut dec, (i * 3) % n_ctx), s);
        }
    }

    #[test]
    fn matched_literal_coder_round_trips() {
        let n_ctx = 16usize;
        let mut data = Vec::new();
        let mut x: u32 = 7;
        for i in 0..40_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push(if i % 2 == 0 {
                (x >> 24) as u8
            } else {
                (i % 11) as u8
            });
        }
        let matched: Vec<Option<u8>> = (0..data.len())
            .map(|i| {
                if i % 2 == 1 {
                    Some((i % 11) as u8)
                } else {
                    None
                }
            })
            .collect();

        let mut enc = RangeEncoder::new();
        let mut em = LitModel::new(n_ctx);
        for (i, &b) in data.iter().enumerate() {
            em.encode(&mut enc, i % n_ctx, b, matched[i]);
        }
        let payload = enc.finish();

        let mut dm = LitModel::new(n_ctx);
        let mut dec = RangeDecoder::new(&payload);
        for (i, &b) in data.iter().enumerate() {
            assert_eq!(
                dm.decode(&mut dec, i % n_ctx, matched[i]),
                b,
                "matched literal mismatch"
            );
        }
        assert!(
            payload.len() < data.len(),
            "matched literals should compress: {}",
            payload.len()
        );
    }

    #[test]
    fn mixed_lit_round_trips() {
        let c1 = 16usize;
        let c2 = 512usize;
        let mut data = Vec::new();
        let mut x: u32 = 11;
        let mut prev = 0u8;
        for _ in 0..50_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let b = if (x >> 27) < 6 {
                b'a' + ((x >> 8) % 26) as u8
            } else if (x >> 27) < 9 {
                prev
            } else {
                (x >> 24) as u8
            };
            data.push(b);
            prev = b;
        }

        let mut enc = RangeEncoder::new();
        let mut em = MixedLitModel::new_with_move(c1, c2, 4);
        let mut prev = 0u8;
        for &b in &data {
            let ctx1 = (prev as usize) % c1;
            let ctx2 = prev as usize;
            em.encode(&mut enc, ctx1, ctx2, b, None);
            prev = b;
        }
        let payload = enc.finish();

        let mut dm = MixedLitModel::new_with_move(c1, c2, 4);
        let mut dec = RangeDecoder::new(&payload);
        let mut prev = 0u8;
        for &b in &data {
            let ctx1 = (prev as usize) % c1;
            let ctx2 = prev as usize;
            assert_eq!(
                dm.decode(&mut dec, ctx1, ctx2, None),
                b,
                "mixed literal mismatch"
            );
            prev = b;
        }
    }

    /// `encode_block` must be byte-identical to the per-literal path for both
    /// specialised adaptation rates and the generic fallback, with matched literals
    /// that agree for a while and then diverge, and with ones that diverge at once.
    #[test]
    fn mixed3_encode_block_matches_per_literal_encode() {
        let mut x: u32 = 7;
        let mut next = || {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            x
        };
        let mut lits = Vec::new();
        let mut p1 = 0u8;
        for _ in 0..50_000 {
            let r = next();
            let byte = if (r >> 28) < 5 {
                b'a' + ((r >> 8) % 26) as u8
            } else {
                p1
            };
            let matched = match (r >> 4) & 3 {
                0 => None,
                1 => Some(byte),                  // agrees on all 8 bits
                2 => Some(byte ^ 0x80),           // diverges on the first bit
                _ => Some(byte ^ (1 << (r % 8))), // diverges somewhere in the middle
            };
            lits.push(Lit3 {
                ctx1: (r % 16) as u16,
                ctx2: ((p1 as u16) << 1) | (r & 1) as u16,
                ctx3: (((p1 as u16) << 4) | ((r >> 12) & 0xF) as u16) % 4096,
                byte,
                matched,
            });
            p1 = byte;
        }
        for move_bits in [MOVE_BITS_FAST, MOVE_BITS, 3] {
            let mut rc = RangeEncoder::new();
            let mut m = MixedLitModel3::new_with_move(16, 512, 4096, move_bits);
            for l in &lits {
                m.encode(
                    &mut rc,
                    l.ctx1 as usize,
                    l.ctx2 as usize,
                    l.ctx3 as usize,
                    l.byte,
                    l.matched,
                );
            }
            let want = rc.finish();
            let got = MixedLitModel3::new_with_move(16, 512, 4096, move_bits)
                .encode_block(lits.iter().copied());
            assert_eq!(want, got, "move_bits {move_bits}");
        }
    }

    #[test]
    fn mixed3_lit_round_trips() {
        let (c1, c2, c3) = (16usize, 512usize, 4096usize);
        let mut data = Vec::new();
        let mut x: u32 = 21;
        let mut p1 = 0u8;
        for _ in 0..60_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let b = if (x >> 27) < 6 {
                b'a' + ((x >> 8) % 26) as u8
            } else {
                p1
            };
            data.push(b);
            p1 = b;
        }
        let mut enc = RangeEncoder::new();
        let mut em = MixedLitModel3::new_with_move(c1, c2, c3, 4);
        let (mut p1, mut p2) = (0u8, 0u8);
        for &b in &data {
            em.encode(
                &mut enc,
                (p1 as usize) % c1,
                p1 as usize,
                ((p1 as usize) << 4) | (p2 >> 4) as usize,
                b,
                None,
            );
            p2 = p1;
            p1 = b;
        }
        let payload = enc.finish();
        let mut dm = MixedLitModel3::new_with_move(c1, c2, c3, 4);
        let mut dec = RangeDecoder::new(&payload);
        let (mut p1, mut p2) = (0u8, 0u8);
        for &b in &data {
            assert_eq!(
                dm.decode(
                    &mut dec,
                    (p1 as usize) % c1,
                    p1 as usize,
                    ((p1 as usize) << 4) | (p2 >> 4) as usize,
                    None
                ),
                b
            );
            p2 = p1;
            p1 = b;
        }
    }
}
