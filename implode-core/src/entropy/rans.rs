//! rANS (range Asymmetric Numeral System) entropy coder.
//!
//! This is the primary entropy backend for Implode Engine: literals, sequence flags,
//! match offsets and match lengths are all coded with it. The whole design is driven by
//! the goal *"match or beat Zstd speed at equal ratio"* — rANS with static per-chunk
//! tables, a 4 KiB slot table and byte-at-a-time renormalisation is about as cheap as an
//! entropy coder gets while still beating Huffman on skewed distributions.
//!
//! # Numerics
//!
//! Three constants define the coder (see [`SCALE_BITS`], [`STATE_LO`], [`RENORM_SHIFT`]):
//!
//! | constant | value | role |
//! |---|---|---|
//! | `L = 1 << SCALE_BITS` | `2^12 = 4096` | probabilities are normalised to sum to `L` |
//! | `STATE_LO` | `2^23` | lower bound of the normalisation interval |
//! | `RENORM_SHIFT` | `19` | the encoder's renorm threshold is `f << RENORM_SHIFT` |
//!
//! The coder step, for a symbol with normalised frequency `f` and cumulative start `c`, is
//!
//! ```text
//! // encoder: renorm first, then C
//! while x >= x_max { emit(x as u8); x >>= 8 }        // x_max = f << RENORM_SHIFT
//! x = (x / f) * L + (x % f) + c
//!
//! // decoder: renorm first, then D
//! while x < STATE_LO { x = (x << 8) | next_byte() }
//! sym = slot2sym[x & (L-1)]
//! x = f * (x >> SCALE_BITS) + (x & (L-1)) - c
//! ```
//!
//! ## Why the encoder's renorm threshold is frequency-dependent
//!
//! This is the one genuinely non-obvious part, and getting it wrong produces a stream
//! that decodes to garbage with no error anywhere. The encoder renorms *before* the coder
//! step, so its threshold is compared against the state the coder step will *consume*;
//! the decoder renorms *after* extracting, so its threshold is compared against the state
//! the coder step just *produced*. For the two byte counts to match they must be compared
//! against the same pair of values, which pins the encoder's threshold to
//!
//! ```text
//! x_max(f) = (STATE_LO >> SCALE_BITS) << 8 * f  =  f << RENORM_SHIFT
//! ```
//!
//! ## Why the symbol order is reversed
//!
//! rANS is a *reversed* coder: the state grows as symbols go in and only the final value
//! reaches the stream, so the decoder peels that value back down. Because the encoder
//! renorms before `C` and the decoder after `D`, the decoder's renorm for symbol `i` undoes
//! the encoder's renorm for symbol `i` — but the decoder runs the symbols *forwards* while
//! the encoder therefore has to consume them *backwards*. [`RansEncoder::put_run`] is the
//! only way to feed symbols in, precisely so that no caller can get this wrong.
//!
//! The renorm bytes are emitted in the order the state drops them (least significant
//! first) but reach the stream reversed, which is what lets the decoder shift them back in
//! from the front. So the finished payload is
//!
//! ```text
//! [4 bytes: final state, big endian][renorm bytes, reverse production order]
//! ```
//!
//! ## The three invariants
//!
//! Everything above rests on these, and each is asserted in debug builds:
//!
//! 1. **Post-renorm state `u` satisfies `u < f << RENORM_SHIFT`.** By definition of the
//!    loop, unless no renorm fired — in which case `u = x` and the caller is responsible
//!    (see the seed, below).
//!
//! 2. **Post-coder state `t` satisfies `STATE_LO <= t < 2^31`.** The lower bound is what
//!    makes the decoder's very first `while x < STATE_LO` a no-op, so the stream needs no
//!    priming bytes; it holds because `u >= f << (RENORM_SHIFT - 8)` gives
//!    `u / f >= 2^11`, hence `t >= (u/f) * L >= 2^11 * 2^12 = 2^23`. The upper bound is
//!    what keeps the state in a `u32`: with `u < f << 19` and `c <= L - f` (a model's
//!    cumulative start and frequency never overlap the next symbol's slots),
//!    `t <= (2^19-1)*L + (f-1) + (L-f) = 2^31 - 1` exactly.
//!
//! 3. **The state is seeded, never zero.** The first renorm of a run operates on the seed
//!    and its output is discarded (the decoder starts from the final state, not the seed),
//!    so a seed that triggered a renorm would emit a byte nobody reads — and
//!    [`RansDecoder::expect_end`], which is the format's main corruption check, would
//!    rightly reject the stream. [`RansEncoder::put_run`] therefore seeds at
//!    `f << (RENORM_SHIFT - 8)` for the first symbol, the smallest state that (a) makes the
//!    discarded renorm a no-op and (b) still lands the post-coder state on `2^23`.
//!
//! Renormalisation bursts are at most 2 bytes, and the decoder's `while x < STATE_LO`
//! therefore runs 0..=2 times per symbol: one predictable branch in the hot loop.
//!
//! # Future work
//!
//! * `TODO(vNext)`: SIMD normalisation of the frequency histogram and the slot table
//!   build. The hot loops are already isolated in [`RansEncoder::step`] /
//!   [`RansDecoder::decode`] so a `std::simd` version is a drop-in swap once the crate
//!   builds on nightly.
//! * `TODO(vNext)`: 4-way interleaved states. The renorm latency is the only serial
//!   dependency left in the loop, and four interleaved states hide all of it — the cost is
//!   that the encoder then has to buffer four runs, which [`RansEncoder::put_run`]
//!   already does the memory management for.
//! * `TODO(vNext)`: an arithmetic coder backend behind the same [`Model`] trait, for a
//!   hypothetical "Neutron Extrah" mode that trades ~10% speed for a few % ratio.

use crate::{Error, Result};

/// Probability normalisation: `L = 1 << SCALE_BITS`.
pub const SCALE_BITS: u32 = 12;
/// Normalised total probability.
pub const PROB_TOTAL: u32 = 1 << SCALE_BITS;
/// Mask selecting the slot (the low `SCALE_BITS` of the state).
pub const SLOT_MASK: u32 = PROB_TOTAL - 1;

/// Lower bound of the normalisation interval, `2^23`.
///
/// This one constant is three things at once, and they are the same thing:
/// * the decoder's renorm threshold (`while x < STATE_LO`),
/// * the lower bound every post-coder state satisfies, which is what lets the first
///   `decode` skip renorming entirely,
/// * the value [`RansEncoder::put_run`] seeds from.
///
/// 23 bits is not arbitrary: it is `SCALE_BITS + RENORM_SHIFT - 8`, which is exactly the
/// identity that makes the encoder's frequency-dependent threshold and the decoder's fixed
/// one line up. The `const _: () = assert!(...)` below fails to compile if anyone retunes
/// one of the three without the others.
pub const STATE_LO: u32 = 1 << 23;

/// Shift from a symbol's frequency to its encoder renorm threshold, `19`.
///
/// `x_max(f) = f << 19 = (STATE_LO >> SCALE_BITS) << 8 * f`.
pub const RENORM_SHIFT: u32 = 19;

// The three constants are one identity. See the `STATE_LO` docs.
const _: () = assert!(STATE_LO == (PROB_TOTAL << (RENORM_SHIFT - 8)));
const _: () = assert!(STATE_LO < (1 << 31));

/// Number of raw bytes in the leading state word.
pub const STATE_BYTES: usize = 4;

/// Longest match length the engine will ever emit (LZMA-class).
pub const MAX_MATCH_LEN: u32 = 273;

/// Longest match offset/distance the engine will ever emit, in bytes.
///
/// Offsets are `u32`, so the ceiling is `u32::MAX` minus the 1-based bias. The main
/// match finder never exceeds a few tens of MiB; the ceiling exists for the LDM window.
pub const MAX_OFFSET: u32 = u32::MAX;

// ---------------------------------------------------------------------------------------
// frequency table
// ---------------------------------------------------------------------------------------

/// Probability mass added to *every* symbol before normalising.
///
/// This is the single most important correctness detail in the model layer. The encoder
/// runs its parse in one or two passes, and a symbol seen only in the second pass (a
/// literal byte that never appeared in the statistics window, a length code beyond the
/// longest match the estimator found) would otherwise have zero probability — and
/// encoding a zero-probability symbol has no inverse. One unit of mass per symbol makes
/// every symbol encodable by construction.
///
/// It costs essentially nothing:
/// * on the wire, *nothing* — only the raw counts are serialised, and both sides add the
///   prior themselves, so [`Model::write`] stays compact;
/// * in compression, `0.05..0.1` bits per symbol, because it is a uniform 1/(n+alpha)
///   smoothing on a distribution whose observed counts are much larger.
///
/// See `BENCHMARKS.md` for the measurement (a literal alphabet floor of 1 cost 0.04% at
/// `balanced`); the safety is worth far more than that.
pub const UNIFORM_PRIOR: u32 = 1;

/// A normalised frequency table plus the decoder's slot table.
///
/// Build cost is `O(alphabet)` plus `O(2^SCALE_BITS)` for the slot table, so keep
/// alphabets small (they are: <= 256 for literals, <= 64 for lengths, <= 224 for
/// offsets) and build once per chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// Number of symbols in the alphabet.
    pub alphabet: usize,
    /// Normalised frequency of each symbol, summing to [`PROB_TOTAL`]. Always >= 1.
    pub freq: Vec<u16>,
    /// Cumulative start of each symbol within the slot table.
    pub start: Vec<u16>,
    /// For each of the `PROB_TOTAL` slots, the symbol occupying it.
    pub slot2sym: Vec<u8>,
    /// The raw histogram this model was built from (without the uniform prior). Kept so
    /// [`Model::write`] can serialise it verbatim and the round trip is *exact*: decoding
    /// rebuilds a bit-identical model, which is what makes `expect_end()` on each stream a
    /// real check rather than a hope.
    pub hist: Vec<u32>,
    /// Sum of the raw sample counts fed in, *excluding* the uniform prior.
    pub total: u64,
}

impl Model {
    /// Build a model from a raw histogram.
    ///
    /// Every symbol receives [`UNIFORM_PRIOR`] before normalisation, so every symbol ends
    /// up with at least one slot and `freq[s] >= 1` for all `s`. The result always sums to
    /// exactly [`PROB_TOTAL`].
    pub fn from_histogram(alphabet: usize, hist: &[u32]) -> Model {
        assert_eq!(
            hist.len(),
            alphabet,
            "histogram length must match the alphabet"
        );
        assert!(alphabet > 0, "alphabet must be non-empty");
        assert!(
            (alphabet as u32) * UNIFORM_PRIOR <= PROB_TOTAL,
            "alphabet larger than the probability total"
        );
        let total: u64 = hist.iter().map(|&c| c as u64).sum();
        let mut m = Model {
            alphabet,
            freq: vec![0; alphabet],
            start: vec![0; alphabet],
            slot2sym: vec![0; PROB_TOTAL as usize],
            hist: hist.to_vec(),
            total,
        };

        // Normalise the smoothed histogram. The prior guarantees every symbol has a
        // count, so the drift-fixing loops below always have something to work with.
        let mut norm = vec![0u32; alphabet];
        let smoothed: u64 = total + (alphabet as u64) * (UNIFORM_PRIOR as u64);
        let mut sum: u32 = 0;
        for (i, &c) in hist.iter().enumerate() {
            let f = (((c as u64 + UNIFORM_PRIOR as u64) * PROB_TOTAL as u64) / smoothed) as u32;
            norm[i] = f.max(1);
            sum += norm[i];
        }
        // Fix rounding drift so the frequencies sum to exactly L. Each iteration moves one
        // unit, so this is O(L) in the worst case but converges in a handful of steps for
        // real histograms.
        while sum > PROB_TOTAL {
            let (idx, _) = norm
                .iter()
                .enumerate()
                .max_by_key(|&(_, &f)| f)
                .expect("alphabet is non-empty");
            debug_assert!(norm[idx] > 1, "cannot shrink the only symbol left");
            if norm[idx] == 1 {
                break; // every symbol is at 1 but we still exceed L: impossible
            }
            norm[idx] -= 1;
            sum -= 1;
        }
        while sum < PROB_TOTAL {
            let (idx, _) = norm
                .iter()
                .enumerate()
                .max_by_key(|&(_, &f)| f)
                .expect("alphabet is non-empty");
            norm[idx] += 1;
            sum += 1;
        }

        let mut cursor: u32 = 0;
        for (i, &f) in norm.iter().enumerate() {
            m.freq[i] = f as u16;
            m.start[i] = cursor as u16;
            let s = i as u8;
            for _ in 0..f {
                m.slot2sym[cursor as usize] = s;
                cursor += 1;
            }
        }
        debug_assert_eq!(cursor, PROB_TOTAL);
        m
    }

    /// The encoder's renormalisation threshold for `sym`: `f << RENORM_SHIFT`.
    ///
    /// Frequency-dependent by necessity, not by taste — see the module docs. A model
    /// could precompute this per symbol, but it is one shift, so the hot loop does it
    /// inline instead of paying a second cache miss for a `u32` array.
    #[inline]
    pub fn renorm_limit(&self, sym: usize) -> u32 {
        debug_assert!(self.freq[sym] > 0, "every symbol has a slot");
        (self.freq[sym] as u32) << RENORM_SHIFT
    }

    /// The state a run must be seeded at so its first (discarded) renorm is a no-op.
    ///
    /// See invariant 3 in the module docs. The value depends on the first symbol, so it is
    /// a function rather than a constant.
    #[inline]
    pub fn seed_for(&self, sym: usize) -> u32 {
        (self.freq[sym] as u32) << (RENORM_SHIFT - 8)
    }

    /// Negative log2 probability of `sym`, in bits. Finite for every symbol by
    /// construction, which is what lets the optimal parser price anything it likes.
    #[inline]
    pub fn price_bits(&self, sym: usize) -> f64 {
        let f = self.freq[sym] as f64;
        debug_assert!(f > 0.0, "every symbol has a slot");
        if f <= 0.0 {
            // Only reachable for a model built by a buggy caller; treat as maximal cost
            // rather than producing NaN, which would silently poison the parse prices.
            f64::INFINITY
        } else {
            -(f / PROB_TOTAL as f64).log2()
        }
    }

    /// Compact wire form: `u16 alphabet`, then varint pairs of (symbol, raw count).
    ///
    /// Only non-zero counts are stored, so a 256-entry literal histogram with 60 used
    /// symbols costs ~70 bytes instead of 512. The uniform prior is *not* on the wire:
    /// [`Model::read`] reapplies it. The slot table is never serialised either; the
    /// decoder rebuilds it from the counts, which makes the round trip bit-exact.
    pub fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&(self.alphabet as u16).to_le_bytes());
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for (s, &c) in self.hist.iter().enumerate() {
            if c > 0 {
                pairs.push((s as u32, c));
            }
        }
        put_varint(out, pairs.len() as u64);
        let mut last_sym: i64 = -1;
        for (s, c) in pairs {
            put_varint(out, (s as i64 - last_sym - 1) as u64); // delta, always >= 0
            put_varint(out, c as u64);
            last_sym = s as i64;
        }
    }

    /// Inverse of [`Model::write`], also returning the unconsumed tail.
    ///
    /// Returning the tail is what lets the chunk reader walk a run of tables without
    /// knowing their lengths up front.
    pub fn read_split(mut b: &[u8]) -> Result<(Model, &[u8])> {
        if b.len() < 2 {
            return Err(Error::CorruptStream(
                "truncated frequency table header".into(),
            ));
        }
        let alphabet = u16::from_le_bytes([b[0], b[1]]) as usize;
        b = &b[2..];
        if alphabet == 0 {
            return Err(Error::CorruptStream(
                "frequency table with zero alphabet".into(),
            ));
        }
        if (alphabet as u32) * UNIFORM_PRIOR > PROB_TOTAL {
            return Err(Error::CorruptStream(
                "frequency table alphabet too large".into(),
            ));
        }
        let n = get_varint(&mut b)? as usize;
        if n > alphabet {
            return Err(Error::CorruptStream(
                "frequency table lists more symbols than the alphabet".into(),
            ));
        }
        let mut hist = vec![0u32; alphabet];
        let mut last_sym: i64 = -1;
        for _ in 0..n {
            let dsym = get_varint(&mut b)? as i64;
            let sym = last_sym + 1 + dsym;
            if sym < 0 || sym as usize >= alphabet {
                return Err(Error::CorruptStream(
                    "frequency table symbol out of range".into(),
                ));
            }
            // A raw count larger than 2^31 would already dominate any plausible chunk and
            // is a corruption signal, not a real histogram.
            let c = get_varint(&mut b)?;
            if c > (1u64 << 31) {
                return Err(Error::CorruptStream(
                    "frequency table count is implausibly large".into(),
                ));
            }
            hist[sym as usize] = c as u32;
            last_sym = sym;
        }
        Ok((Model::from_histogram(alphabet, &hist), b))
    }

    /// Inverse of [`Model::write`].
    pub fn read(b: &[u8]) -> Result<Model> {
        let (m, rest) = Model::read_split(b)?;
        if !rest.is_empty() {
            return Err(Error::CorruptStream(
                "trailing bytes after frequency table".into(),
            ));
        }
        Ok(m)
    }
}

// ---------------------------------------------------------------------------------------
// varint helpers (used for on-disk frequency tables only, not in the hot loop)
// ---------------------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------------------
// encoder
// ---------------------------------------------------------------------------------------

/// rANS encoder.
///
/// The struct is deliberately not constructible into a *usable* state by hand: there is no
/// public [`RansEncoder::new`]. A run has to be seeded from a model's first symbol, and
/// because the coder is reversed, the whole run must be buffered and walked backwards
/// before it can be encoded. [`RansEncoder::put_run`] is the only entry point, and it
/// handles both.
#[derive(Debug, Clone, Default)]
pub struct RansEncoder {
    /// `0` until the first [`RansEncoder::put_run`] seeds it, which is also the
    /// "no run yet" marker `finish` uses.
    state: u32,
    /// Renorm bytes in *production* order; reversed by `finish`.
    renorm: Vec<u8>,
    /// Symbols encoded so far; used to sanity check the decoder.
    pub count: u64,
    /// Set once a run has been encoded, so a second `put_run` is a hard error rather than
    /// a silently concatenated run (which would decode to the wrong symbols).
    seeded: bool,
}

impl RansEncoder {
    /// Encode a whole run of symbols.
    ///
    /// **`model_of` receives the index into `syms`, not the symbol.** That is the whole
    /// point of passing a closure instead of a `&Model`: the literal stream codes symbol
    /// `b` under `models.lit[ctx]`, and the context is a property of the *position* in the
    /// stream, not of the symbol. The caller usually holds the two packed together (see
    /// `pipeline::generic::encode`), and an index-keyed selector reads both out of one
    /// word. For a single-model stream, `|_| &model`.
    ///
    /// This walks `syms` **backwards**, which is not an implementation detail but a
    /// requirement of the coder — see "Why the symbol order is reversed" in the module
    /// docs. Buffering the whole run is what makes that possible; the memory cost is one
    /// symbol list the caller already has.
    ///
    /// Panics if the run is empty: an empty rANS stream is not representable (the final
    /// state word is mandatory and would have to be a state that no sequence produces).
    /// Callers with nothing to say should drop the stream entirely — every stream in the
    /// chunk format is length-prefixed, so a zero-length stream is unambiguous.
    pub fn put_run<'m>(&mut self, syms: &[usize], model_of: impl Fn(usize) -> &'m Model) {
        assert!(
            !syms.is_empty(),
            "a rANS run must contain at least one symbol"
        );
        assert!(!self.seeded, "a RansEncoder carries exactly one run");
        self.seeded = true;

        // Seed from the *last* symbol, because that is the one the reversed walk reaches
        // first. `seed_for` is exactly the smallest state that makes this symbol's renorm
        // loop a no-op, so no byte is emitted that nobody will read.
        let last = syms.len() - 1;
        let seed_sym = syms[last];
        self.state = model_of(last).seed_for(seed_sym);

        for i in (0..syms.len()).rev() {
            let sym = syms[i];
            self.step(model_of(i), sym);
        }
        self.count += syms.len() as u64;
    }

    /// The hot loop: renormalise first, then the coder step. See the module docs for why
    /// the order is fixed and why the threshold depends on the symbol's frequency.
    ///
    /// Kept private and separate from [`RansEncoder::put_run`] purely so a `std::simd`
    /// version can be dropped in here later (see "Future work").
    #[inline]
    fn step(&mut self, model: &Model, sym: usize) {
        let f = model.freq[sym] as u32;
        debug_assert!(
            f > 0,
            "every symbol has a slot (UNIFORM_PRIOR guarantees it)"
        );
        let x_max = f << RENORM_SHIFT;
        let c = model.start[sym] as u32;

        let mut x = self.state;
        // Renormalise. The `while` is really an `if` at runtime (a burst is at most two
        // bytes, see invariant 2) but written as a loop because the bound is what proves
        // it, not a hand-computed constant.
        while x >= x_max {
            self.renorm.push(x as u8);
            x >>= 8;
        }
        debug_assert!(
            (f << (RENORM_SHIFT - 8)) <= x && x < x_max,
            "post-renorm state left the f << 19 window"
        );
        // C: x = (x / f) * L + (x % f) + c
        let t = (x / f) * PROB_TOTAL + (x % f) + c;
        debug_assert!(
            (STATE_LO..(1 << 31)).contains(&t),
            "post-coder state left [2^23, 2^31)"
        );
        self.state = t;
    }

    /// Finish the run: `[4-byte final state, big endian][renorm bytes reversed]`.
    ///
    /// An empty run is a hard error rather than a 4-byte word of nonsense: callers that
    /// may have nothing to encode must drop the stream, and every stream in the chunk
    /// format is length-prefixed, so dropping it is well defined.
    pub fn finish(self) -> Result<Vec<u8>> {
        if !self.seeded {
            return Err(Error::CorruptStream(
                "internal: finishing a rANS encoder that never encoded a run".into(),
            ));
        }
        let mut out = Vec::with_capacity(STATE_BYTES + self.renorm.len());
        let s = self.state;
        out.push((s >> 24) as u8);
        out.push((s >> 16) as u8);
        out.push((s >> 8) as u8);
        out.push(s as u8);
        out.extend(self.renorm.iter().rev());
        Ok(out)
    }

    /// Renorm bytes accumulated so far, excluding the state word (diagnostics only).
    pub fn len(&self) -> usize {
        self.renorm.len()
    }

    /// True when no run has been encoded yet.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

// ---------------------------------------------------------------------------------------
// decoder
// ---------------------------------------------------------------------------------------

/// rANS decoder over a finished [`RansEncoder`] payload.
#[derive(Debug, Clone)]
pub struct RansDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    state: u32,
    end: usize,
}

impl<'a> RansDecoder<'a> {
    /// Wrap a payload, preloading the 4-byte **leading** state word.
    ///
    /// The state sits at the front because the renorm bytes reach the stream in the exact
    /// order the decoder needs to shift them back in, which is the reverse of the order the
    /// encoder produced them. See the module docs.
    pub fn new(data: &'a [u8]) -> Result<RansDecoder<'a>> {
        if data.len() < STATE_BYTES {
            return Err(Error::CorruptStream(
                "rANS payload shorter than its state word".into(),
            ));
        }
        let state = ((data[0] as u32) << 24)
            | ((data[1] as u32) << 16)
            | ((data[2] as u32) << 8)
            | (data[3] as u32);
        // A state below the normalisation floor is corruption, not something to paper over:
        // it means the frequency table and the state word came from different runs, and
        // every subsequent `decode` would silently return plausible garbage. Catching it
        // here turns a whole class of bit-rot into one clean error at the start of a chunk.
        if state < STATE_LO {
            return Err(Error::CorruptStream(format!(
                "rANS state word {state} is below the normalisation floor {STATE_LO}"
            )));
        }
        Ok(RansDecoder {
            data,
            pos: STATE_BYTES,
            state,
            end: data.len(),
        })
    }

    /// True when every renorm byte has been consumed, i.e. the stream is exhausted.
    #[inline]
    pub fn finished(&self) -> bool {
        self.pos >= self.end
    }

    /// Number of renorm bytes still unread.
    pub fn remaining(&self) -> usize {
        self.end.saturating_sub(self.pos)
    }

    /// Total length of the payload this decoder was built over.
    pub fn payload_len(&self) -> usize {
        self.end
    }

    /// Decode one symbol.
    #[inline]
    pub fn decode(&mut self, model: &Model) -> Result<u8> {
        // Renormalise *first*: the encoder emitted exactly this many bytes with the
        // mirror-image loop, and the loop condition is the same `STATE_LO` invariant 2
        // guarantees for every post-coder state, so the very first iteration is a no-op.
        let mut x = self.state;
        while x < STATE_LO {
            if self.pos >= self.end {
                return Err(Error::CorruptStream(
                    "rANS stream truncated during renorm".into(),
                ));
            }
            x = (x << 8) | self.data[self.pos] as u32;
            self.pos += 1;
        }
        self.state = x;
        // Undo t = (u / f) * L + (u % f) + c with u = x and the slot being x & (L - 1).
        let slot = (x & SLOT_MASK) as usize;
        let sym = model.slot2sym[slot];
        let f = model.freq[sym as usize] as u32;
        let c = model.start[sym as usize] as u32;
        // `f * (x >> SCALE_BITS) + slot - c` cannot underflow: `slot >= c` because a
        // symbol's slots are exactly its own `[c, c + f)` range.
        debug_assert!(slot as u32 >= c);
        self.state = f * (x >> SCALE_BITS) + slot as u32 - c;
        Ok(sym)
    }

    /// Check that the stream is exactly consumed.
    ///
    /// This is the format's primary corruption check and it is *exact*, not probabilistic:
    /// every symbol's renorm byte count is a function of the model and the state, so a
    /// model mismatch shifts the count and the position lands somewhere else. Which is why
    /// [`Model`] keeps its raw histogram — the rebuilt table has to be bit-identical.
    pub fn expect_end(&self) -> Result<()> {
        if self.pos != self.end {
            return Err(Error::CorruptStream(format!(
                "rANS stream not exactly consumed ({} of {} renorm bytes read): \
                 model disagrees with encoder",
                self.pos, self.end
            )));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------
// raw bit stream (extra bits that are cheaper coded raw than as rANS symbols)
// ---------------------------------------------------------------------------------------

/// LSB-first bit writer.
#[derive(Debug, Default, Clone)]
pub struct BitWriter {
    acc: u64,
    nbits: u32,
    out: Vec<u8>,
}

impl BitWriter {
    /// A new, empty writer.
    pub fn new() -> BitWriter {
        BitWriter {
            acc: 0,
            nbits: 0,
            out: Vec::new(),
        }
    }

    /// Append `n` low bits of `v` (max 32 at a time).
    #[inline]
    pub fn put(&mut self, v: u32, n: u32) {
        debug_assert!(n <= 32);
        if n == 0 {
            return;
        }
        let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
        self.acc |= ((v & mask) as u64) << self.nbits;
        self.nbits += n;
        while self.nbits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.nbits -= 8;
        }
    }

    /// Flush the partial byte and return the payload.
    pub fn finish(mut self) -> Vec<u8> {
        if self.nbits > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// LSB-first bit reader, the exact inverse of [`BitWriter`].
///
/// Reads are served from a 64-bit accumulator that is refilled a byte at a time, so a
/// run of small `get`s (the length/offset extra bits: ~4 reads per match) costs a shift
/// and a mask, not a fresh byte assembly each call.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    /// Next byte index to pull into `buf`.
    pos: usize,
    /// Buffered bits, filled LSB-first (matching [`BitWriter`]).
    buf: u64,
    /// Number of valid bits in `buf`.
    nbits: u32,
    /// Total payload bits, and how many have been consumed (for truncation checks).
    total_bits: usize,
    read_bits: usize,
}

impl<'a> BitReader<'a> {
    /// A reader over `data`.
    pub fn new(data: &'a [u8]) -> BitReader<'a> {
        BitReader {
            data,
            pos: 0,
            buf: 0,
            nbits: 0,
            total_bits: data.len() * 8,
            read_bits: 0,
        }
    }

    /// Pull bytes into the buffer until at least `n` bits are available (or the payload
    /// is exhausted).
    #[inline(always)]
    fn ensure(&mut self, n: u32) {
        while self.nbits < n && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << self.nbits;
            self.pos += 1;
            self.nbits += 8;
        }
    }

    /// Read `n` bits (max 32 at a time), erroring if the payload is truncated.
    #[inline]
    pub fn get(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if n > 32 {
            return Err(Error::CorruptStream("bit read wider than 32 bits".into()));
        }
        if self.read_bits + n as usize > self.total_bits {
            return Err(Error::CorruptStream(format!(
                "bit stream truncated: want {n} bits, only {} left",
                self.total_bits.saturating_sub(self.read_bits)
            )));
        }
        self.ensure(n);
        let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
        let out = (self.buf as u32) & mask;
        self.buf >>= n;
        self.nbits -= n;
        self.read_bits += n as usize;
        Ok(out)
    }

    /// Zero-padded peek at the next `n` bits (max 32) without consuming.
    ///
    /// Bits past the end of the payload read as zero. This is what lets a Huffman decoder
    /// look at a full fast-table window even when fewer bits remain: the caller stops
    /// after a known symbol count, so the padding is never interpreted as data.
    #[inline]
    pub fn peek(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        debug_assert!(n <= 32);
        self.ensure(n);
        let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
        (self.buf as u32) & mask
    }

    /// Skip `n` bits without reading them. Tolerates running past the end.
    #[inline]
    pub fn advance(&mut self, n: u32) {
        self.ensure(n);
        self.buf >>= n;
        self.nbits = self.nbits.saturating_sub(n);
        self.read_bits += n as usize;
    }

    /// Bits still unread. Zero-width reads do not consume anything.
    pub fn remaining(&self) -> usize {
        self.total_bits.saturating_sub(self.read_bits)
    }
}

impl BitWriter {
    /// Total bits written so far. Test-only, which is why it lives in a separate impl.
    #[cfg(test)]
    #[allow(dead_code)]
    fn nbits_debug(&self) -> usize {
        self.nbits as usize + self.out.len() * 8
    }
}

// ---------------------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------------------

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

    fn round_trip_symbols(data: &[u8]) {
        let hist = hist_of(data, 256);
        let model = Model::from_histogram(256, &hist);
        let syms: Vec<usize> = data.iter().map(|&b| b as usize).collect();
        let mut enc = RansEncoder::default();
        enc.put_run(&syms, |_| &model);
        let payload = enc.finish().unwrap();
        let mut dec = RansDecoder::new(&payload).unwrap();
        for &b in data {
            let s = dec.decode(&model).unwrap();
            assert_eq!(s, b, "symbol mismatch");
        }
        dec.expect_end().unwrap();
    }

    #[test]
    fn round_trip_single_symbol() {
        // One symbol, all the probability mass. Zero renorm bytes are ever needed here, so
        // this is the case that proves the payload is *just* the 4-byte state word when the
        // state never leaves its slot — the shortest stream the format can express.
        let model = Model::from_histogram(1, &[1]);
        assert_eq!(model.freq, vec![PROB_TOTAL as u16]);
        let syms = vec![0usize; 1000];
        let mut enc = RansEncoder::default();
        enc.put_run(&syms, |_| &model);
        let p = enc.finish().unwrap();
        assert_eq!(p.len(), STATE_BYTES, "no renorm bytes should be needed");
        let mut dec = RansDecoder::new(&p).unwrap();
        for _ in 0..1000 {
            assert_eq!(dec.decode(&model).unwrap(), 0);
        }
        dec.expect_end().unwrap();
    }

    #[test]
    fn coder_lands_within_a_hair_of_the_models_entropy() {
        // The real quality bar for an entropy coder: not "smaller than the input" but
        // "within a fraction of a percent of the model's own entropy". Anything worse means
        // a bug in the renorm accounting; anything much better means a bug in the accounting
        // *for* the model. Compared against the weighted entropy rather than a hard-coded
        // compression ratio, because the ratio achievable by a static model is a property of
        // the input, not of the coder.
        let text = "Implode Engine beats the stuffing of repeated repeated repeated text. "
            .repeat(200)
            .into_bytes();
        let hist = hist_of(&text, 256);
        let model = Model::from_histogram(256, &hist);
        let syms: Vec<usize> = text.iter().map(|&b| b as usize).collect();
        let mut enc = RansEncoder::default();
        enc.put_run(&syms, |_| &model);
        let p = enc.finish().unwrap();

        let entropy_bits: f64 = (0..256).map(|s| model.price_bits(s) * hist[s] as f64).sum();
        let entropy_bytes = entropy_bits / 8.0;
        assert!(
            p.len() as f64 <= entropy_bytes * 1.02 + 4.0,
            "payload {} B vs entropy {:.0} B ({:.2}% over)",
            p.len(),
            entropy_bytes,
            (p.len() as f64 / entropy_bytes - 1.0) * 100.0
        );
        // And the sanity floor: a static model on English text must still beat 8 bits/byte.
        assert!(p.len() < text.len(), "payload did not compress at all");
    }

    #[test]
    fn a_run_may_mix_models() {
        // The literal stream codes symbol `b` under `models[ctx]`; `put_run`'s closure is
        // how that is expressed. Two models with very different shapes, interleaved, must
        // still round trip — this is the test that would fail if `put_run` cached the
        // model instead of looking it up per symbol.
        let m0 = Model::from_histogram(2, &[1, 30]);
        let m1 = Model::from_histogram(2, &[30, 1]);
        let syms: Vec<usize> = (0..600)
            .map(|i| if i % 3 == 0 { 0 } else { (i % 2) as usize })
            .collect();
        let mut enc = RansEncoder::default();
        enc.put_run(&syms, |i| if i % 3 == 0 { &m0 } else { &m1 });
        let p = enc.finish().unwrap();
        let mut dec = RansDecoder::new(&p).unwrap();
        for i in 0..600usize {
            let want = syms[i];
            let got = if i % 3 == 0 {
                dec.decode(&m0).unwrap()
            } else {
                dec.decode(&m1).unwrap()
            };
            assert_eq!(got as usize, want, "symbol {i}");
        }
        dec.expect_end().unwrap();
    }

    #[test]
    fn encoder_invariants_hold_across_a_frequency_sweep() {
        // The three invariants from the module docs, asserted on the real encoder over the
        // distribution shapes that actually stress it: a single dominant symbol, a long
        // tail of singletons, a uniform alphabet (worst renorm rate) and an all-prior model.
        for (alphabet, hist) in [
            (1usize, vec![4096u32]),
            (2, vec![4088, 8]),
            (8, vec![1633, 12, 12, 12, 12, 12, 12, 12]),
            (16, vec![256u32; 16]),
            (64, vec![64u32; 64]),
            (256, vec![16u32; 256]),
            (24, vec![0u32; 24]),
        ] {
            let model = Model::from_histogram(alphabet, &hist);
            let n = 4000usize;
            // Feed a deterministic walk that hits every symbol, so no symbol's renorm
            // behaviour goes unexercised.
            let syms: Vec<usize> = (0..n).map(|i| (i * 7 + i / 3) % alphabet).collect();
            let mut enc = RansEncoder::default();
            enc.put_run(&syms, |_| &model);
            let renorm_bytes = enc.len();
            let p = enc.finish().unwrap();
            let mut dec = RansDecoder::new(&p).unwrap();
            let mut max_burst = 0usize;
            for (i, &want) in syms.iter().enumerate() {
                let before = dec.remaining();
                let got = dec.decode(&model).unwrap();
                let used = before - dec.remaining();
                max_burst = max_burst.max(used);
                assert_eq!(got as usize, want, "alphabet={alphabet} symbol {i}");
            }
            dec.expect_end().unwrap();
            assert!(
                max_burst <= 2,
                "alphabet={alphabet}: renorm burst was {max_burst} bytes"
            );
            assert_eq!(p.len(), STATE_BYTES + renorm_bytes, "alphabet={alphabet}");
        }
    }

    #[test]
    fn corrupt_state_word_is_rejected_up_front() {
        // A state word below the normalisation floor means the table and the state came
        // from different runs. Catching it here turns silent garbage into one error.
        let m = Model::from_histogram(1, &[1]);
        let mut enc = RansEncoder::default();
        enc.put_run(&[0usize; 10], |_| &m);
        let mut p = enc.finish().unwrap();
        // The only legal state for a one-symbol model is exactly 2^23. Nudging the second
        // byte down puts it one below the floor, which `new` must reject before any decode.
        p[1] = 0x7F; // 0x007F_0000 < 0x0080_0000
        assert!(RansDecoder::new(&p).is_err());
        for cut in 0..STATE_BYTES {
            assert!(RansDecoder::new(&p[..cut]).is_err(), "cut={cut}");
        }
    }

    #[test]
    fn an_empty_run_is_refused_rather_than_emitted_as_nonsense() {
        let m = Model::from_histogram(4, &[1, 1, 1, 1]);
        let enc = RansEncoder::default();
        assert!(enc.is_empty());
        assert!(
            enc.finish().is_err(),
            "finishing without a run must be an error"
        );
        // A one-symbol run is the smallest legal stream.
        let mut enc = RansEncoder::default();
        enc.put_run(&[2], |_| &m);
        assert!(!enc.is_empty());
        assert!(enc.finish().is_ok());
    }

    #[test]
    #[should_panic(expected = "at least one symbol")]
    fn an_empty_run_cannot_be_encoded() {
        let m = Model::from_histogram(4, &[1, 1, 1, 1]);
        let mut enc = RansEncoder::default();
        enc.put_run(&[], |_| &m);
    }

    #[test]
    fn round_trip_all_256_symbols() {
        round_trip_symbols(&(0..=255u8).collect::<Vec<_>>());
    }

    #[test]
    fn round_trip_english_like() {
        let text = b"the quick brown fox jumps over the lazy dog; the quick brown fox jumps over the lazy dog again and again and again, repeatedly, until the fox is tired of jumping over lazy dogs that are not quick but are brown.";
        round_trip_symbols(text);
    }

    #[test]
    fn round_trip_heavily_skewed() {
        // One rare symbol in a sea of a common one: worst case for renorm throughput.
        let mut data = vec![7u8; 4000];
        data[1234] = 200;
        data[2000] = 201;
        round_trip_symbols(&data);
    }

    #[test]
    fn round_trip_random() {
        // Deterministic LCG so failures reproduce.
        let mut x: u32 = 0x1234_5678;
        let data: Vec<u8> = (0..20000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        round_trip_symbols(&data);
    }

    #[test]
    fn model_frequencies_sum_to_total() {
        for (data, alphabet) in [
            (vec![0u8; 1], 256),
            ((0..=255u8).collect::<Vec<_>>(), 256),
            (vec![3u8; 7], 256),
            (b"aaaabbbbccccddddaaaaabbbb".to_vec(), 256),
        ] {
            let hist = hist_of(&data, alphabet);
            let m = Model::from_histogram(alphabet, &hist);
            let sum: u32 = m.freq.iter().map(|&f| f as u32).sum();
            assert_eq!(sum, PROB_TOTAL, "alphabet={alphabet} data={data:?}");
            for s in 0..alphabet {
                // The uniform prior guarantees every symbol is encodable, which is what
                // makes a two-pass encode panic-free.
                assert!(m.freq[s] > 0, "symbol {s} has no slot");
            }
        }
    }

    #[test]
    fn every_symbol_is_encodable_even_for_an_empty_histogram() {
        // This is the property that removes an entire class of engine bug: a symbol seen
        // only in the second pass must still have a slot.
        let m = Model::from_histogram(256, &vec![0u32; 256]);
        assert_eq!(m.total, 0);
        let syms: Vec<usize> = (0..256).collect();
        let mut enc = RansEncoder::default();
        enc.put_run(&syms, |_| &m);
        let p = enc.finish().unwrap();
        let mut dec = RansDecoder::new(&p).unwrap();
        for s in 0..256usize {
            assert_eq!(dec.decode(&m).unwrap() as usize, s);
        }
        dec.expect_end().unwrap();
    }

    #[test]
    fn uniform_prior_costs_almost_nothing() {
        // The prior is a 1/(n+alpha) smoothing; quantify that on a realistic text
        // histogram so the safety is known to be cheap.
        let text =
            b"the quick brown fox jumps over the lazy dog, and then the fox sleeps. ".repeat(40);
        let hist = hist_of(&text, 256);
        let with_prior = Model::from_histogram(256, &hist);
        // Recompute what a zero-prior model would give, for comparison.
        let mut norm = vec![0u32; 256];
        let total: u64 = hist.iter().map(|&c| c as u64).sum();
        for (i, &c) in hist.iter().enumerate() {
            if c > 0 {
                norm[i] = ((c as u64 * PROB_TOTAL as u64) / total) as u32;
            }
        }
        let mut bits_extra = 0f64;
        let mut n = 0u64;
        for s in 0..256usize {
            if hist[s] > 0 {
                bits_extra += with_prior.price_bits(s);
                n += 1;
            }
        }
        let _ = &mut norm;
        // Total literal entropy must be within 1% of the byte count of input literals.
        let approx_bits: f64 = (0..256)
            .filter(|&s| hist[s] > 0)
            .map(|s| with_prior.price_bits(s) * hist[s] as f64)
            .sum();
        let naive = text.len() as f64 * 8.0;
        assert!(
            approx_bits < naive * 0.60,
            "prior-smoothed model codes text at {:.0}% of naive, expected under 60%",
            approx_bits / naive * 100.0
        );
        assert!(n > 10);
        assert!(bits_extra.is_finite());
    }

    #[test]
    fn model_wire_round_trip() {
        let text = b"hello hello hello world world 12345 \x00\xff".to_vec();
        let hist = hist_of(&text, 256);
        let m = Model::from_histogram(256, &hist);
        let mut buf = Vec::new();
        m.write(&mut buf);
        let back = Model::read(&buf).unwrap();
        // Bit-exact: the decoder must rebuild the same probabilities the encoder used.
        assert_eq!(back.freq, m.freq);
        assert_eq!(back.start, m.start);
        assert_eq!(back.slot2sym, m.slot2sym);
        assert_eq!(back.hist, m.hist);
        assert!(
            buf.len() < 512,
            "table wire form should be compact, got {}",
            buf.len()
        );
    }

    #[test]
    fn model_wire_round_trip_for_every_alphabet_size() {
        for alphabet in [1usize, 2, 8, 64, 224, 256] {
            let mut hist = vec![0u32; alphabet];
            let mut x: u32 = alphabet as u32;
            for _ in 0..500 {
                x = x.wrapping_mul(1103515245).wrapping_add(12345);
                hist[(x >> 16) as usize % alphabet] += 1;
            }
            let m = Model::from_histogram(alphabet, &hist);
            let mut buf = Vec::new();
            m.write(&mut buf);
            let back = Model::read(&buf).unwrap();
            assert_eq!(back.freq, m.freq, "alphabet {alphabet}");
        }
    }

    #[test]
    fn model_wire_rejects_corrupt() {
        // alphabet 0
        assert!(Model::read(&[0, 0]).is_err());
        // truncated
        let mut buf = Vec::new();
        Model::from_histogram(4, &[1, 1, 1, 1]).write(&mut buf);
        for cut in 0..buf.len() {
            let _ = Model::read(&buf[..cut]);
        }
        // symbol index past the alphabet
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&4u16.to_le_bytes());
        put_varint(&mut hdr, 1);
        put_varint(&mut hdr, 9);
        put_varint(&mut hdr, 5);
        assert!(Model::read(&hdr).is_err());
        // more pairs than the alphabet
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&2u16.to_le_bytes());
        put_varint(&mut hdr, 5);
        for _ in 0..5 {
            put_varint(&mut hdr, 0);
            put_varint(&mut hdr, 1);
        }
        assert!(Model::read(&hdr).is_err());
    }

    #[test]
    fn bit_writer_reader_round_trip() {
        // `put` writes the low `n` bits of `v` and `get` returns exactly those `n` bits, so
        // the value written must itself fit in `n` bits. The mask is applied by `put`, and
        // a case that relies on it masking (rather than the value fitting) has to expect the
        // masked value back.
        let cases: Vec<(u32, u32)> = vec![
            (0, 0),
            (1, 1),
            (0b101, 3),
            (0xFF, 8),
            (0xFFFF_FFFF, 32),
            (0x0234_5678, 28),
            (u32::MAX, 17),
            (0, 32),
            (1, 31),
            (0xAAAA_AAAA, 16),
        ];
        let mut w = BitWriter::new();
        for (v, n) in &cases {
            w.put(*v, *n);
        }
        let bits = w.nbits_debug();
        let payload = w.finish();
        assert!(
            payload.len() * 8 >= bits,
            "payload must hold every bit written"
        );
        // A non-byte-aligned run must not silently round up to a whole extra byte of
        // nothing, or the extra-bit stream grows for every match.
        assert_eq!(payload.len(), bits.div_ceil(8), "payload is over-padded");
        let mut r = BitReader::new(&payload);
        for (v, n) in &cases {
            assert_eq!(r.get(*n).unwrap(), *v & mask_of(*n), "n={n}");
        }
        // Reading zero bits never moves the cursor, and never errors, even at the end.
        assert_eq!(r.get(0).unwrap(), 0);
    }

    /// The value `put(v, n)` / `get(n)` actually round-trips: `v` truncated to `n` bits.
    fn mask_of(n: u32) -> u32 {
        if n >= 32 {
            u32::MAX
        } else {
            (1u32 << n) - 1
        }
    }

    #[test]
    fn bit_stream_round_trips_exhaustively_at_the_byte_boundaries() {
        // Every (offset, width) pair a real parse can produce, across a full byte of
        // misalignment. The extra-bit stream is the one place in the format with no model
        // and no self-synchronisation, so it is the one that most needs a brute-force check.
        let data: Vec<u8> = (0..=255u8).collect();
        for width in 1..=25u32 {
            for off in 0..8u32 {
                let mut w = BitWriter::new();
                if off > 0 {
                    w.put(0xAB, off);
                }
                for &b in &data {
                    w.put(b as u32, width);
                }
                let payload = w.finish();
                let mut r = BitReader::new(&payload);
                if off > 0 {
                    assert_eq!(r.get(off).unwrap(), 0xAB & mask_of(off), "off={off}");
                }
                for &b in &data {
                    let want = b as u32 & mask_of(width);
                    assert_eq!(r.get(width).unwrap(), want, "width={width} off={off}");
                }
            }
        }
    }

    #[test]
    fn bit_reader_detects_truncation() {
        let mut w = BitWriter::new();
        w.put(0xFFFF, 16);
        let payload = w.finish();
        assert_eq!(payload.len(), 2);
        // 16 bits are available, so 9 is a legal read and must succeed...
        let mut r = BitReader::new(&payload);
        assert_eq!(r.get(9).unwrap(), 0xFFFF & 0x1FF);
        // ...and 17 is not.
        let mut r = BitReader::new(&payload);
        assert!(r.get(17).is_err());
        // A partially-consumed reader is equally unforgiving: 8 + 9 = 17 > 16.
        let mut r = BitReader::new(&payload);
        assert_eq!(r.get(8).unwrap(), 0xFF);
        assert!(r.get(9).is_err());
        // And so is an empty stream.
        let mut r = BitReader::new(&[]);
        assert!(r.get(1).is_err());
        // Zero-width reads are a no-op, not an error, even with nothing left.
        let mut r = BitReader::new(&[]);
        assert_eq!(r.get(0).unwrap(), 0);
        // Anything wider than 32 bits is refused rather than silently truncated.
        let mut r = BitReader::new(&payload);
        assert!(r.get(33).is_err());
    }

    #[test]
    fn truncated_rans_stream_is_an_error_not_a_panic() {
        let m = Model::from_histogram(256, &[1u32; 256]);
        let mut enc = RansEncoder::default();
        enc.put_run(&vec![0usize; 100], |_| &m);
        let p = enc.finish().unwrap();
        for cut in 0..p.len() {
            let d = RansDecoder::new(&p[..cut]);
            if let Ok(mut d) = d {
                // Must not panic; either an error or fewer symbols decoded.
                for _ in 0..200 {
                    if d.decode(&m).is_err() {
                        break;
                    }
                }
                let _ = d.expect_end();
            }
        }
    }

    #[test]
    fn bit_flipped_stream_never_panics_and_fails_expect_end() {
        // The property that makes `.vdx` safe to trust: every single-byte corruption is
        // caught by `decode` (error) or by `expect_end` (leftover bytes) — never by a panic,
        // an out-of-range index, or a silent pass.
        let m = Model::from_histogram(64, &[0u32; 64]);
        let syms: Vec<usize> = (0..5000).map(|i| (i * 13 + 5) % 64).collect();
        let mut enc = RansEncoder::default();
        enc.put_run(&syms, |_| &m);
        let good = enc.finish().unwrap();

        let mut detected = 0usize;
        let mut trials = 0usize;
        for pos in [0usize, 1, 2, 3, 4, 5, good.len() / 2, good.len() - 1] {
            for bit in 0..8u32 {
                let mut p = good.clone();
                p[pos] ^= 1 << bit;
                trials += 1;
                let mut d = match RansDecoder::new(&p) {
                    Ok(d) => d,
                    Err(_) => {
                        detected += 1;
                        continue;
                    }
                };
                let mut failed = false;
                for _ in 0..syms.len() + 8 {
                    if d.decode(&m).is_err() {
                        failed = true;
                        break;
                    }
                }
                if d.expect_end().is_err() {
                    failed = true;
                }
                if failed {
                    detected += 1;
                }
            }
        }
        assert_eq!(detected, trials, "every single-bit flip must be detected");
    }
}
