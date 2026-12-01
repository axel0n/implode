//! LZ match finding: hash-chain matcher with three parsing strategies.
//!
//! # Data layout
//!
//! The matcher runs over a single combined buffer
//!
//! ```text
//! [ dictionary ][ input ]
//! ^ data_start      ^ end
//! ```
//!
//! so a match may point backwards out of the input and into the dictionary without any
//! special casing; that is the whole trick behind [`crate::dict`]. Offsets are 1-based
//! distances (`offset == 1` means "the byte immediately before the cursor"), which is
//! what both the encoder and the decoder agree on.
//!
//! # Search structures
//!
//! * `head[hash]` — most recent position with that hash.
//! * `chain[pos & mask]` — the next older position with the same hash.
//!
//! Positions live in the combined buffer, `0` is the "null" sentinel meaning "no
//! candidate", so a real position is stored as `pos + 1`. That is the standard trick to
//! keep the tables allocation-free of an extra validity bitmap.
//!
//! # Strategies
//!
//! * [`Parse::Greedy`] — take the first match the chain offers. Fastest, worst ratio.
//! * [`Parse::Lazy`] — look one (or two) positions ahead before committing, matching the
//!   classic `deflate`/`zstd` lazy evaluation.
//! * [`Parse::Optimal`] — dynamic programming over token prices, using the entropy
//!   coders' own `-log2 p` estimates. Best ratio, needs a price table up front.
//!
//! The parse loop lives in [`crate::pipeline::generic`] because it needs the price
//! tables; the *search* lives here.

use crate::entropy::rans::MAX_MATCH_LEN;

/// Trait for match finders — enables polymorphism between hash-chain and binary tree matchers.
pub trait MatchFinderBase<'a> {
    fn dict_len(&self) -> usize;
    fn config(&self) -> &Config;
    fn max_len_at(&self, pos: usize) -> u32;
    fn advance(&mut self, pos: usize);
    fn catch_up(&mut self, from: usize, to: usize);
    /// Insert `from..to`, but only every `step`-th position. `step == 1` is
    /// [`MatchFinderBase::catch_up`]. Used by the measurement knob that skips
    /// index entries inside long matches (`IMPLODE_INSERT_STRIDE`).
    fn catch_up_step(&mut self, from: usize, to: usize, step: usize) {
        if step <= 1 {
            self.catch_up(from, to);
            return;
        }
        let mut p = from;
        while p < to {
            self.advance(p);
            p += step;
        }
    }
    fn prime_dictionary(&mut self);
    fn best_match(&self, pos: usize) -> Option<Match>;
    fn candidates(&self, pos: usize, max_candidates: usize) -> Vec<Match>;
    /// Write the candidate list into a caller-owned buffer. Implementations that can
    /// fill it in place should override this; the default is the allocating wrapper.
    fn candidates_into(&self, pos: usize, max_candidates: usize, out: &mut Vec<Match>) {
        *out = self.candidates(pos, max_candidates);
    }
    fn byte(&self, pos: usize) -> u8;
    fn buf(&self) -> &'a [u8];
}

/// Length of the hash key in bytes. 5 keeps most text matches and costs 2 loads.
pub const HASH_KEY: usize = 5;

/// A candidate match: 1-based distance and length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    /// 1-based distance back to the match start.
    pub offset: u32,
    /// Match length in bytes (>= [`MatchFinder::min_match`]).
    pub len: u32,
}

/// How sequences are chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parse {
    /// Take the first acceptable match.
    Greedy,
    /// Evaluate the next position too and prefer a match there if it is longer.
    Lazy,
    /// Full dynamic programming over token prices.
    Optimal,
    /// Multi-hash match finder (multiple hash tables with different salts).
    /// Best for repetitive data with variable prefixes (e.g., "line N: ...").
    MultiHash,
}

/// Tunables for a [`MatchFinder`], normally derived from a [`crate::Mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Search strategy.
    pub parse: Parse,
    /// Minimum match length considered.
    pub min_match: u32,
    /// Hash chain walk depth.
    pub depth: u32,
    /// Maximum match distance, in bytes.
    pub window: u32,
    /// Bits of hash table index.
    pub hash_bits: u32,
    /// Number of hash tables for MultiHash (1 = single hash, 2-4 = multi-hash).
    /// Each hash uses a different salt, catching different repetitive patterns.
    pub hash_count: u32,
    /// Number of positions to look ahead for lazy parsing (1 = classic lazy, 2 = lazier).
    pub lazy_ahead: u32,
    /// Minimum length increase to prefer a match over a literal (lazy parsing).
    pub lazy_min_gain: u32,
    /// How many candidate matches the optimal parser keeps per position.
    pub opt_candidates: u32,
    /// How far back the "hash chain 3-way" optimisation is allowed to skip.
    /// 0 disables it.
    pub chain3: bool,
    /// Nice length: stop the chain walk once a candidate this long is found, but
    /// only on the `best_match` path (`max_candidates == 1`). The optimal parser
    /// asks for N candidates and always gets the full walk — capping there would
    /// trade ratio for nothing, since the DP needs the whole list to price well.
    pub nice_len: u32,
}

impl Config {
    /// Config for a mode at the given level effort.
    ///
    /// Level (0-based) lets the CLI expose `--level` on top of the three named modes,
    /// which is how the benchmark harness sweeps effort.
    pub fn for_mode(mode: crate::Mode, level: u8) -> Config {
        let level = level.min(9) as u32;
        let mut cfg = match mode {
            // The low-effort point: shallower finder, small window, no filter trials.
            // Level picks the chain depth. L0 (the default) at depth 3 matches zstd -12
            // on size at ~29 % less time than the old fixed depth 11, which L4 keeps
            // byte-for-byte. Above L4 the deeper walk buys ~1 % for ~2x time; Balanced
            // is the better buy there, so the ladder stops at 64.
            crate::Mode::Fast => Config {
                parse: Parse::Greedy,
                min_match: 4,
                depth: [3, 4, 6, 8, 11, 16, 24, 32, 48, 64][level as usize],
                window: 2 << 20,
                hash_bits: 16,
                hash_count: 1,
                lazy_ahead: 0,
                lazy_min_gain: 0,
                opt_candidates: 0,
                chain3: false,
                nice_len: if level <= 4 { 32 } else { 64 },
            },
            // Middle tier: the historical lazy/level ladder.
            crate::Mode::Balanced => Config {
                parse: Parse::Lazy,
                min_match: 4,
                depth: 8 + level * 3,
                window: 8 << 20,
                hash_bits: 20,
                hash_count: 2,
                lazy_ahead: 1 + (level >= 3) as u32,
                lazy_min_gain: 1 + (level >= 3) as u32,
                opt_candidates: 4,
                chain3: level >= 3,
                nice_len: 48 + 2 * level,
            },
            // Default production point: the former Balanced L4 shape.
            crate::Mode::Neutron => Config {
                parse: Parse::Optimal,
                min_match: 4,
                depth: if level == 0 { 8 } else { 128 },
                window: 64 << 20, // clamped to MAX_CHAIN_ENTRIES today
                hash_bits: 20,
                hash_count: 2,
                lazy_ahead: 0,
                lazy_min_gain: 0,
                opt_candidates: 4,
                chain3: true,
                nice_len: 56,
            },
            // No time budget. This is the measured gated-Neutron shape for now; the
            // Hadron tuning pass will raise depth/candidates/model work later.
            crate::Mode::Hadron | crate::Mode::BytePlane4 => Config {
                parse: Parse::Optimal,
                min_match: 4,
                depth: if level == 0 { 8 } else { 128 },
                window: 64 << 20,
                hash_bits: 20,
                hash_count: 2,
                lazy_ahead: 0,
                lazy_min_gain: 0,
                opt_candidates: 4,
                chain3: true,
                nice_len: 56,
            },
            // Photon streaming uses the cheap Balanced codec; browsing spends the
            // encode-side search on ratio, then decodes only the requested chunks.
            crate::Mode::PhotonStreaming => Config {
                parse: Parse::Optimal,
                min_match: 4,
                depth: if level == 0 { 8 } else { 128 },
                window: 64 << 20,
                hash_bits: 20,
                hash_count: 2,
                lazy_ahead: 0,
                lazy_min_gain: 0,
                opt_candidates: 4,
                chain3: true,
                nice_len: 56,
            },
            crate::Mode::PhotonBrowsing => Config {
                parse: Parse::Optimal,
                min_match: 4,
                depth: if level == 0 { 8 } else { 128 },
                window: 64 << 20,
                hash_bits: 20,
                hash_count: 2,
                lazy_ahead: 0,
                lazy_min_gain: 0,
                opt_candidates: 4,
                chain3: true,
                nice_len: 56,
            },
        };
        // Measurement-only overrides for the depth/nice-length sweep. They are read
        // once per finder (per chunk), not per position, and are inert unless the
        // environment asks for them. Production callers never set them.
        if let Ok(v) = std::env::var("IMPLODE_DEPTH") {
            if let Ok(v) = v.parse::<u32>() {
                cfg.depth = v.clamp(1, 256);
            }
        }
        if let Ok(v) = std::env::var("IMPLODE_NICE") {
            if let Ok(v) = v.parse::<u32>() {
                cfg.nice_len = v.clamp(4, 4096);
            }
        }
        if let Ok(v) = std::env::var("IMPLODE_HASH_BITS") {
            if let Ok(v) = v.parse::<u32>() {
                cfg.hash_bits = v.clamp(10, 22);
            }
        }
        cfg
    }
}

/// Hash-chain match finder over a combined dictionary + input buffer.
pub struct MatchFinder<'a> {
    data: &'a [u8],
    /// Offset in `data` where the real input begins.
    data_start: usize,
    /// Offset in `data` where the real input ends.
    data_end: usize,
    head: Vec<u32>,
    chain: Vec<u32>,
    /// Mask for `head` — also the hash function's output mask.
    mask: usize,
    /// Mask for `chain`, sizing it to the reachable window.
    ///
    /// Deliberately *not* the same as [`MatchFinder::mask`]. The chain is indexed by
    /// position, not by hash, so its period must be at least the match window: with a
    /// shared mask, every position `2^hash_bits` apart would land on the same slot and
    /// overwrite an unrelated entry, silently losing candidates for a 15-bit hash table
    /// once the input passed 32 KiB. It is easy to conflate the two because both are
    /// "the mask", so they are separate fields with separate names.
    chain_mask: usize,
    cfg: Config,
    /// Positions are inserted in increasing order, so this is a cheap "how much of the
    /// table is valid" bound for chain walks.
    inserted: usize,
}

impl<'a> MatchFinder<'a> {
    /// Create a finder over `data`, where `data[..data_start]` is dictionary content that
    /// may be matched into and `data[data_start..data_end]` is the input proper.
    pub fn new(data: &'a [u8], data_start: usize, data_end: usize, cfg: Config) -> MatchFinder<'a> {
        let bits = cfg.hash_bits.clamp(10, 22);
        let mask = (1usize << bits) - 1;
        // One chain slot per position the matcher can still reach, rounded up to a power
        // of two. Anything older than `window` is unreachable (`candidates` breaks on
        // `off > window`), so a chain period below the window would alias two live
        // positions and corrupt their links; a period above it is pure wasted RAM.
        let reachable = (data_end + 1).min(cfg.window as usize + 1);
        let n = reachable.next_power_of_two().clamp(1 << 10, 1 << 27);
        MatchFinder {
            data,
            data_start,
            data_end,
            head: vec![0u32; mask + 1],
            chain: vec![0u32; n],
            mask,
            chain_mask: n - 1,
            cfg,
            inserted: 0,
        }
    }

    /// Number of dictionary bytes available to match into.
    pub fn dict_len(&self) -> usize {
        self.data_start
    }

    /// The tunables in use.
    pub fn config(&self) -> &Config {
        &self.cfg
    }

    #[inline]
    fn hash(&self, pos: usize) -> usize {
        // Read 8 bytes when we can (fast path, no bounds drama) and fold down to
        // `hash_bits`; fall back to a short key near the end of the buffer.
        let k = &self.data[pos..];
        if k.len() >= 8 {
            let v = u64::from_le_bytes(k[..8].try_into().unwrap());
            // 64-bit mix (splitmix64 finaliser) — cheap and good avalanche.
            let mut h = v.wrapping_mul(0x9E3779B97F4A7C15);
            h ^= h >> 29;
            h = h.wrapping_mul(0xBF58476D1CE4E5B9);
            ((h ^ (h >> 32)) as usize) & self.mask
        } else {
            let mut h: usize = 0;
            for &b in k.iter().take(HASH_KEY) {
                h = h.wrapping_mul(31).wrapping_add(b as usize);
            }
            h & self.mask
        }
    }

    /// Insert every dictionary position into the hash tables.
    ///
    /// Must be called before parsing so early input bytes can reference dictionary
    /// content. Positions closer to `data_start` win ties, which is what we want: the
    /// dictionary is the most "recent" history for the first bytes of input.
    pub fn prime_dictionary(&mut self) {
        let end = self.data_start.min(self.data.len());
        let mut pos = 0usize;
        while pos + self.cfg.min_match as usize <= end {
            self.insert(pos);
            pos += 1;
        }
        // Keep only the newest `window` bytes of dictionary history.
        self.trim(0);
    }

    #[inline]
    fn insert(&mut self, pos: usize) {
        let h = self.hash(pos);
        // `chain_mask`, not `mask`: the chain is indexed by position, so its period must
        // cover the window. See the field docs.
        let slot = &mut self.chain[pos & self.chain_mask];
        *slot = self.head[h];
        self.head[h] = (pos + 1) as u32;
        if pos + 1 > self.inserted {
            self.inserted = pos + 1;
        }
    }

    /// Drop dictionary history that has fallen out of the window.
    ///
    /// Cheap trick: rather than maintaining a per-position "too old" flag we simply
    /// re-insert the surviving dictionary window back into a fresh chain from the
    /// oldest in-window position forward. Called once, not per byte.
    fn trim(&mut self, _input_start: usize) {
        // Positions < `input_start - window` are unreachable; the chain links pointing at them will be
        // rejected by `search` anyway, so nothing to do. This function exists as the
        // single place where that policy is documented and where a future
        // "generational chain" optimisation would hook in.
    }

    /// Maximum match length possible at `pos` (bounded by the end of the input).
    #[inline]
    pub fn max_len_at(&self, pos: usize) -> u32 {
        (self.data_end - pos) as u32
    }

    /// Compare `data[pos..]` with `data[pos-off..]`, returning the match length
    /// (capped at `limit`).
    #[inline]
    fn compare(&self, pos: usize, off: usize, limit: u32) -> u32 {
        let a = pos;
        let b = pos - off;
        let n = (limit as usize).min(self.data_end - a);
        if n <= 1 {
            return if n == 1 && self.data[a] == self.data[b] {
                1
            } else {
                0
            };
        }
        // 8-byte-at-a-time compare. The overlapping case (off < 8) must stay byte-wise,
        // because reading `data[a..a+8]` may overlap the bytes being produced.
        if off >= 8 {
            let mut i = 0usize;
            // 32 bytes per iteration: four unaligned loads ORed together, so long
            // matches cost one branch per 32 bytes instead of per 8. On mismatch
            // fall through to the 8-byte loop, which locates the exact byte.
            // SAFETY: all loads are `read_unaligned` (match starts are arbitrary
            // byte offsets) and bounded by `n` (see the loop conditions).
            while i + 32 <= n {
                unsafe {
                    let p = self.data.as_ptr();
                    let x0 = p.add(a + i).cast::<u64>().read_unaligned();
                    let y0 = p.add(b + i).cast::<u64>().read_unaligned();
                    let x1 = p.add(a + i + 8).cast::<u64>().read_unaligned();
                    let y1 = p.add(b + i + 8).cast::<u64>().read_unaligned();
                    let x2 = p.add(a + i + 16).cast::<u64>().read_unaligned();
                    let y2 = p.add(b + i + 16).cast::<u64>().read_unaligned();
                    let x3 = p.add(a + i + 24).cast::<u64>().read_unaligned();
                    let y3 = p.add(b + i + 24).cast::<u64>().read_unaligned();
                    if (x0 ^ y0) | (x1 ^ y1) | (x2 ^ y2) | (x3 ^ y3) != 0 {
                        break;
                    }
                }
                i += 32;
            }
            while i + 8 <= n {
                // `read_unaligned`, not `*ptr`: matches start at arbitrary byte offsets
                // inside the buffer, so the address is generally not 8-byte aligned.
                // `*ptr` would be a debug-build panic and UB in release. On x86-64 and
                // AArch64 the unaligned load costs nothing, so this is still one `mov`.
                let x = unsafe { self.data.as_ptr().add(a + i).cast::<u64>().read_unaligned() };
                let y = unsafe { self.data.as_ptr().add(b + i).cast::<u64>().read_unaligned() };
                if x != y {
                    return (i + ((x ^ y).trailing_zeros() >> 3) as usize) as u32;
                }
                i += 8;
            }
            while i < n {
                if self.data[a + i] != self.data[b + i] {
                    return i as u32;
                }
                i += 1;
            }
            n as u32
        } else {
            let mut i = 0usize;
            while i < n {
                if self.data[a + i] != self.data[b + i] {
                    return i as u32;
                }
                i += 1;
            }
            n as u32
        }
    }

    /// Walk the hash chain at `pos` and write the best `max_candidates` matches into
    /// `out`, longest first, ties toward the newer (smaller) offset.
    ///
    /// This is the DP's hot path: `parse_optimal_range` calls it at every byte. The old
    /// implementation collected every candidate into stack arrays, then allocated a
    /// `Vec`, sorted it and truncated. Here the top-K is maintained directly (K is 4 at
    /// Balanced L5, not 20) and the caller's buffer is reused, so the DP does no
    /// allocation and no comparison sort per position. The ordering is exactly the same
    /// total order `sort_by` produced: lengths are compared first, offsets (all distinct,
    /// because a chain holds each position once) break ties.
    ///
    /// `max_candidates == 0` means unlimited (only sensible for small `depth`).
    pub fn candidates_into(&self, pos: usize, max_candidates: usize, out: &mut Vec<Match>) {
        out.clear();
        let min_match = self.cfg.min_match as usize;
        if pos + min_match > self.data_end {
            return;
        }
        let max_len = (self.data_end - pos).min(MAX_MATCH_LEN as usize);
        let window = self.cfg.window as usize;
        let depth = self.cfg.depth as usize;
        // MatchFinder depths top out at 35 (Balanced L9), so 64 covers both the capped
        // and the "unlimited" call.
        const TOP: usize = 64;
        let cap = if max_candidates == 0 {
            TOP
        } else {
            max_candidates.min(TOP)
        };
        let mut top = [Match { offset: 0, len: 0 }; TOP];
        let mut n = 0usize;
        let mut cur = self.head[self.hash(pos)];
        let mut steps = 0usize;

        'walk: while cur != 0 {
            let cand = (cur - 1) as usize;
            cur = self.chain[cand & self.chain_mask];
            if cand >= pos {
                continue; // defensive: never match forward
            }
            let off = pos - cand;
            if off > window {
                break;
            }
            // Optional 3-way chain walk: most matches already died on the first byte, so
            // spending two chain hops to test three candidates is a net win when the
            // chain is short relative to the budget.
            let cand2 = if self.cfg.chain3 && steps + 2 <= depth && cur != 0 {
                let c2 = (cur - 1) as usize;
                cur = self.chain[c2 & self.chain_mask];
                if c2 < pos && pos - c2 <= window {
                    Some(c2)
                } else {
                    None
                }
            } else {
                None
            };
            steps += if cand2.is_some() { 2 } else { 1 };

            for c in [Some(cand), cand2].into_iter().flatten() {
                let off = (pos - c) as u32;
                let len = self.compare(pos, off as usize, max_len as u32);
                if len < self.cfg.min_match {
                    continue;
                }
                // Insert into the sorted top-K, dropping the worst element when full.
                let mut j = n.min(cap);
                while j > 0 {
                    let prev = top[j - 1];
                    if prev.len > len || (prev.len == len && prev.offset <= off) {
                        break;
                    }
                    j -= 1;
                }
                if j < cap {
                    let end = n.min(cap - 1);
                    let mut k = end;
                    while k > j {
                        top[k] = top[k - 1];
                        k -= 1;
                    }
                    top[j] = Match { offset: off, len };
                    if n < cap {
                        n += 1;
                    }
                }
                // Nice-length early exit, best_match path only: a match this long is
                // worth taking without walking the rest of the chain. The optimal parser
                // (max_candidates > 1) always gets the full list.
                if max_candidates == 1 && len >= self.cfg.nice_len {
                    break 'walk;
                }
            }
            if steps >= depth {
                break;
            }
        }

        out.extend_from_slice(&top[..n]);
    }

    /// Collecting wrapper around [`MatchFinder::candidates_into`].
    pub fn candidates(&self, pos: usize, max_candidates: usize) -> Vec<Match> {
        let mut out = Vec::new();
        self.candidates_into(pos, max_candidates, &mut out);
        out
    }

    /// Fast path used by greedy and lazy parsing: the best match at `pos`, or `None`.
    ///
    /// Identical results to `candidates(pos, 1).into_iter().next()` by construction —
    /// longest wins, ties go to the smaller offset, the nice-length exit fires under
    /// the same condition — but with no `Vec`, no sort and no seen-set: chain
    /// positions are distinct, so offsets are distinct, so dedup can only remove
    /// nothing. The greedy loop calls this once per position (plus once per lazy
    /// lookahead), which is what makes the allocation and the `sort_by` worth
    /// removing.
    pub fn best_match(&self, pos: usize) -> Option<Match> {
        let min_match = self.cfg.min_match;
        if pos + min_match as usize > self.data_end {
            return None;
        }
        let max_len = (self.data_end - pos).min(MAX_MATCH_LEN as usize);
        let window = self.cfg.window as usize;
        let depth = self.cfg.depth as usize;
        let mut cur = self.head[self.hash(pos)];
        let mut steps = 0usize;
        let mut best: Option<Match> = None;
        // Inline max with candidates()' tiebreak (longest; ties to smaller offset):
        // order-independent, so the walk order doesn't matter, only the set.
        let consider = |off: u32, len: u32, best: &mut Option<Match>| {
            let replace = match *best {
                None => true,
                Some(b) => len > b.len || (len == b.len && off < b.offset),
            };
            if replace {
                *best = Some(Match { offset: off, len });
            }
        };

        'walk: while cur != 0 {
            let cand = (cur - 1) as usize;
            cur = self.chain[cand & self.chain_mask];
            if cand >= pos {
                continue; // defensive: never match forward
            }
            let off = pos - cand;
            if off > window {
                break;
            }
            // Optional 3-way chain walk: most matches already died on the first byte, so
            // spending two chain hops to test three candidates is a net win when the
            // chain is short relative to the budget.
            let cand2 = if self.cfg.chain3 && steps + 2 <= depth && cur != 0 {
                let c2 = (cur - 1) as usize;
                cur = self.chain[c2 & self.chain_mask];
                if c2 < pos && pos - c2 <= window {
                    Some(c2)
                } else {
                    None
                }
            } else {
                None
            };
            steps += if cand2.is_some() { 2 } else { 1 };

            for c in [Some(cand), cand2].into_iter().flatten() {
                let off = (pos - c) as u32;
                let len = self.compare(pos, off as usize, max_len as u32);
                if len >= min_match {
                    consider(off, len, &mut best);
                    // Nice-length early exit, best_match path only: a match this
                    // long is worth taking without walking the rest of the chain.
                    if len >= self.cfg.nice_len {
                        break 'walk;
                    }
                }
            }
            if steps >= depth {
                break;
            }
        }
        best
    }

    /// Insert `pos` into the hash tables. The parse loops call this as they advance.
    #[inline]
    pub fn advance(&mut self, pos: usize) {
        if pos + self.cfg.min_match as usize <= self.data_end {
            self.insert(pos);
        }
    }

    /// Insert every position in `[from, to)` — used after a sequence to catch up the
    /// tables over bytes that the caller skipped.
    pub fn catch_up(&mut self, from: usize, to: usize) {
        let mm = self.cfg.min_match as usize;
        let mut p = from;
        while p + mm <= to {
            self.insert(p);
            p += 1;
        }
    }

    /// Byte at `pos` in the combined buffer.
    #[inline]
    pub fn byte(&self, pos: usize) -> u8 {
        self.data[pos]
    }

    /// The combined buffer (dictionary + input).
    #[inline]
    pub fn buf(&self) -> &'a [u8] {
        self.data
    }
}

impl<'a> MatchFinderBase<'a> for MatchFinder<'a> {
    fn dict_len(&self) -> usize {
        self.dict_len()
    }
    fn config(&self) -> &Config {
        self.config()
    }
    fn max_len_at(&self, pos: usize) -> u32 {
        self.max_len_at(pos)
    }
    fn advance(&mut self, pos: usize) {
        self.advance(pos);
    }
    fn catch_up(&mut self, from: usize, to: usize) {
        self.catch_up(from, to);
    }
    fn prime_dictionary(&mut self) {
        self.prime_dictionary();
    }
    fn best_match(&self, pos: usize) -> Option<Match> {
        self.best_match(pos)
    }
    fn candidates(&self, pos: usize, max_candidates: usize) -> Vec<Match> {
        self.candidates(pos, max_candidates)
    }
    fn candidates_into(&self, pos: usize, max_candidates: usize, out: &mut Vec<Match>) {
        self.candidates_into(pos, max_candidates, out)
    }
    fn byte(&self, pos: usize) -> u8 {
        self.byte(pos)
    }
    fn buf(&self) -> &'a [u8] {
        self.buf()
    }
}

// =======================================================================================
// Multi-Hash Match Finder (for repetitive data with variable prefixes)
// =======================================================================================
//
// The problem: repetitive data with variable prefixes (e.g., "line N: the quick...")
// hashes to different buckets per line because the prefix "line N: " changes.
// A single hash table misses the long common suffix ("the quick brown fox...").
//
// What multi-salt buys: independent tables decorrelate hash-collision pathologies —
// a pathological pile-up under one salt is unlikely under all of them — and give the
// chain walk a second chance at candidates the first table's depth budget cut off.
// What it does *not* do: match bytes that differ. "line 0:" and "line 1:" hash
// differently under every salt, so the suffix still has to be found by the parse
// (literals over the prefix, then a match). Offset-shifted keys are the follow-up;
// see BENCHMARKS.md.
pub struct MultiHashMatchFinder<'a> {
    data: &'a [u8],
    data_start: usize,
    data_end: usize,
    heads: Vec<Vec<u32>>,
    chains: Vec<Vec<u32>>,
    mask: usize,
    chain_mask: usize,
    salts: [u64; 4],
    ntables: usize,
    cfg: Config,
    inserted: usize,
}

impl<'a> MultiHashMatchFinder<'a> {
    /// Salts for the independent hash tables (splitmix64-style constants).
    const SALTS: [u64; 4] = [
        0x9E3779B97F4A7C15,
        0xBF58476D1CE4E5B9,
        0x94D049BB133111EB,
        0x5F3564950D3F7A3D,
    ];

    /// Create a finder over `data`, where `data[..data_start]` is dictionary content
    /// and `data[data_start..data_end]` is the input proper.
    pub fn new(
        data: &'a [u8],
        data_start: usize,
        data_end: usize,
        cfg: Config,
    ) -> MultiHashMatchFinder<'a> {
        let bits = cfg.hash_bits.clamp(10, 22);
        let mask = (1usize << bits) - 1;
        let reachable = (data_end + 1).min(cfg.window as usize + 1);
        let n = reachable.next_power_of_two().clamp(1 << 10, 1 << 27);
        let count = cfg.hash_count.clamp(1, 4) as usize;
        let mut salts = Self::SALTS;
        let s0 = salts[0];
        salts[count..].fill(s0);
        MultiHashMatchFinder {
            data,
            data_start,
            data_end,
            heads: (0..count).map(|_| vec![0u32; mask + 1]).collect(),
            chains: (0..count).map(|_| vec![0u32; n]).collect(),
            mask,
            chain_mask: n - 1,
            salts,
            ntables: count,
            cfg,
            inserted: 0,
        }
    }

    /// Number of dictionary bytes available to match into.
    pub fn dict_len(&self) -> usize {
        self.data_start
    }

    /// The tunables in use.
    pub fn config(&self) -> &Config {
        &self.cfg
    }

    #[inline]
    fn hash_with_salt(&self, pos: usize, salt: u64) -> usize {
        let k = &self.data[pos..];
        if k.len() >= 8 {
            let v = u64::from_le_bytes(k[..8].try_into().unwrap());
            let mut h = v.wrapping_mul(salt);
            h ^= h >> 29;
            h = h.wrapping_mul(0xBF58476D1CE4E5B9);
            ((h ^ (h >> 32)) as usize) & self.mask
        } else {
            let mut h: usize = 0;
            for &b in k.iter().take(HASH_KEY) {
                h = h.wrapping_mul(31).wrapping_add(b as usize);
            }
            h & self.mask
        }
    }

    /// Insert position `pos` into every hash table.
    fn insert_all(&mut self, pos: usize) {
        // Copy the salts first: `salts` is a fixed array, so this is a 32-byte
        // memcpy, not an allocation. (An earlier version cloned a `Vec` here —
        // one allocation per input byte.)
        let salts = self.salts;
        let chain_mask = self.chain_mask;
        for t in 0..self.ntables {
            let h = self.hash_with_salt(pos, salts[t]);
            self.chains[t][pos & chain_mask] = self.heads[t][h];
            self.heads[t][h] = (pos + 1) as u32;
        }
        if pos + 1 > self.inserted {
            self.inserted = pos + 1;
        }
    }

    /// Insert every dictionary position into all hash tables.
    pub fn prime_dictionary(&mut self) {
        let end = self.data_start.min(self.data.len());
        let mut pos = 0usize;
        while pos + self.cfg.min_match as usize <= end {
            self.insert_all(pos);
            pos += 1;
        }
    }

    /// Insert `pos` into all hash tables.
    #[inline]
    pub fn advance(&mut self, pos: usize) {
        if pos + self.cfg.min_match as usize <= self.data_end {
            self.insert_all(pos);
        }
    }

    /// Insert every position in `[from, to)`.
    pub fn catch_up(&mut self, from: usize, to: usize) {
        let mm = self.cfg.min_match as usize;
        let mut p = from;
        while p + mm <= to {
            self.insert_all(p);
            p += 1;
        }
    }

    /// Maximum match length possible at `pos`.
    #[inline]
    pub fn max_len_at(&self, pos: usize) -> u32 {
        (self.data_end - pos) as u32
    }

    /// Compare `data[pos..]` with `data[pos-off..]`, returning the match length.
    #[inline]
    fn compare(&self, pos: usize, off: usize, limit: u32) -> u32 {
        let a = pos;
        let b = pos - off;
        let n = (limit as usize).min(self.data_end - a);
        if n <= 1 {
            return if n == 1 && self.data[a] == self.data[b] {
                1
            } else {
                0
            };
        }
        if off >= 8 {
            let mut i = 0usize;
            // 32 bytes per iteration (see `MatchFinder::compare`): four ORed loads,
            // one branch per 32 bytes on long matches.
            // SAFETY: `read_unaligned`, bounded by `n`.
            while i + 32 <= n {
                unsafe {
                    let p = self.data.as_ptr();
                    let x0 = p.add(a + i).cast::<u64>().read_unaligned();
                    let y0 = p.add(b + i).cast::<u64>().read_unaligned();
                    let x1 = p.add(a + i + 8).cast::<u64>().read_unaligned();
                    let y1 = p.add(b + i + 8).cast::<u64>().read_unaligned();
                    let x2 = p.add(a + i + 16).cast::<u64>().read_unaligned();
                    let y2 = p.add(b + i + 16).cast::<u64>().read_unaligned();
                    let x3 = p.add(a + i + 24).cast::<u64>().read_unaligned();
                    let y3 = p.add(b + i + 24).cast::<u64>().read_unaligned();
                    if (x0 ^ y0) | (x1 ^ y1) | (x2 ^ y2) | (x3 ^ y3) != 0 {
                        break;
                    }
                }
                i += 32;
            }
            while i + 8 <= n {
                let x = unsafe { self.data.as_ptr().add(a + i).cast::<u64>().read_unaligned() };
                let y = unsafe { self.data.as_ptr().add(b + i).cast::<u64>().read_unaligned() };
                if x != y {
                    return (i + ((x ^ y).trailing_zeros() >> 3) as usize) as u32;
                }
                i += 8;
            }
            while i < n {
                if self.data[a + i] != self.data[b + i] {
                    return i as u32;
                }
                i += 1;
            }
            n as u32
        } else {
            let mut i = 0usize;
            while i < n {
                if self.data[a + i] != self.data[b + i] {
                    return i as u32;
                }
                i += 1;
            }
            n as u32
        }
    }

    /// Walk every hash table and return candidates with `len >= min_match`,
    /// longest first, deduplicated by offset and capped at `max_candidates`.
    pub fn candidates(&self, pos: usize, max_candidates: usize) -> Vec<Match> {
        let mut out: Vec<Match> = Vec::new();
        let min_match = self.cfg.min_match as usize;
        if pos + min_match > self.data_end {
            return out;
        }
        let max_len = (self.data_end - pos).min(MAX_MATCH_LEN as usize);
        let window = self.cfg.window as usize;
        // Fixed search budget, split across tables: two tables each walk half the
        // chain depth. Without this, N tables cost N x the single-table walk.
        let ntables = self.heads.len().max(1);
        let depth = (self.cfg.depth as usize / ntables).max(1);
        let mut seen: Vec<u32> = Vec::with_capacity(depth * ntables);

        'tables: for t in 0..self.heads.len() {
            let mut cur = self.heads[t][self.hash_with_salt(pos, self.salts[t])];
            let mut steps = 0usize;
            while cur != 0 {
                let cand = (cur - 1) as usize;
                cur = self.chains[t][cand & self.chain_mask];
                if cand >= pos {
                    continue;
                }
                let off = pos - cand;
                if off > window {
                    break;
                }
                let cand2 = if self.cfg.chain3 && steps + 2 <= depth && cur != 0 {
                    let c2 = (cur - 1) as usize;
                    cur = self.chains[t][c2 & self.chain_mask];
                    if c2 < pos && pos - c2 <= window {
                        Some(c2)
                    } else {
                        None
                    }
                } else {
                    None
                };
                steps += if cand2.is_some() { 2 } else { 1 };
                for c in [Some(cand), cand2].into_iter().flatten() {
                    let off = (pos - c) as u32;
                    if seen.contains(&off) {
                        continue;
                    }
                    let len = self.compare(pos, off as usize, max_len as u32);
                    if len >= self.cfg.min_match {
                        seen.push(off);
                        out.push(Match { offset: off, len });
                        // Nice-length early exit, best_match path only (see
                        // `MatchFinder::candidates`). A hit here also skips the
                        // remaining tables: good enough is good enough.
                        if max_candidates == 1 && len >= self.cfg.nice_len {
                            break 'tables;
                        }
                    }
                }
                if steps >= depth {
                    break;
                }
            }
        }

        out.sort_by(|x, y| y.len.cmp(&x.len).then(x.offset.cmp(&y.offset)));
        if max_candidates > 0 && out.len() > max_candidates {
            out.truncate(max_candidates);
        }
        out
    }

    /// Fast path: the best match at `pos`, or `None`.
    pub fn best_match(&self, pos: usize) -> Option<Match> {
        self.candidates(pos, 1).into_iter().next()
    }

    /// Byte at `pos` in the combined buffer.
    #[inline]
    pub fn byte(&self, pos: usize) -> u8 {
        self.data[pos]
    }

    /// The combined buffer (dictionary + input).
    #[inline]
    pub fn buf(&self) -> &'a [u8] {
        self.data
    }
}

impl<'a> MatchFinderBase<'a> for MultiHashMatchFinder<'a> {
    fn dict_len(&self) -> usize {
        self.dict_len()
    }
    fn config(&self) -> &Config {
        self.config()
    }
    fn max_len_at(&self, pos: usize) -> u32 {
        self.max_len_at(pos)
    }
    fn advance(&mut self, pos: usize) {
        self.advance(pos);
    }
    fn catch_up(&mut self, from: usize, to: usize) {
        self.catch_up(from, to);
    }
    fn prime_dictionary(&mut self) {
        self.prime_dictionary();
    }
    fn best_match(&self, pos: usize) -> Option<Match> {
        self.best_match(pos)
    }
    fn candidates(&self, pos: usize, max_candidates: usize) -> Vec<Match> {
        self.candidates(pos, max_candidates)
    }
    fn byte(&self, pos: usize) -> u8 {
        self.byte(pos)
    }
    fn buf(&self) -> &'a [u8] {
        self.buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_fast() -> Config {
        Config::for_mode(crate::Mode::Fast, 0)
    }

    /// A finder whose hash tables hold every position before `up_to` — the state a real
    /// parse loop is in when it asks about `up_to`.
    ///
    /// [`MatchFinder::new`] deliberately leaves the tables empty: populating them is the
    /// caller's job (`prime_dictionary` for the dictionary prefix, then `advance` per
    /// position as the cursor moves). A finder that was never advanced has empty tables,
    /// so `best_match` on it answers `None` for *every* position, no matter how
    /// repetitive the input is. Tests that forget this look like they are testing the
    /// matcher and are really testing `vec![0; n]`.
    fn primed<'a>(data: &'a [u8], data_start: usize, up_to: usize, cfg: Config) -> MatchFinder<'a> {
        let mut mf = MatchFinder::new(data, data_start, data.len(), cfg);
        if data_start > 0 {
            mf.prime_dictionary();
        }
        for p in data_start..up_to {
            mf.advance(p);
        }
        mf
    }

    /// The load-bearing invariant: copying `m.len` bytes from `pos - m.offset` really does
    /// reproduce `data[pos..pos + m.len]`, overlap included. Asserting only offsets and
    /// lengths would pass even if `compare` returned a length one byte too long, which is
    /// the classic way an LZ matcher produces a decoder-side overrun.
    fn copy_is_faithful(data: &[u8], pos: usize, m: Match) -> bool {
        let off = m.offset as usize;
        let n = m.len as usize;
        if off == 0 || pos < off || pos + n > data.len() {
            return false;
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            // Byte-wise, so overlapping (off < n) matches are modelled the same way a
            // decoder would extend them.
            out.push(data[pos - off + (i % off.min(n))]);
        }
        out == data[pos..pos + n]
    }

    #[test]
    fn best_match_agrees_with_candidates_cap_1() {
        // The allocation-free best_match must return exactly what the collecting
        // path returns: longest wins, ties to the smaller offset. Sweep a mix of
        // periodic, textual and random inputs at every position.
        let mut periodic = Vec::new();
        for i in 0..3000 {
            periodic.extend_from_slice(format!("line {i}: the quick brown fox\n").as_bytes());
        }
        let mut x: u32 = 7;
        let random: Vec<u8> = (0..3000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        for cfg in [
            Config::for_mode(crate::Mode::Fast, 0),
            Config::for_mode(crate::Mode::Balanced, 3),
        ] {
            for data in [&periodic, &random] {
                let n = data.len();
                let mut mf = MatchFinder::new(data, 0, n, cfg);
                for pos in 0..n {
                    mf.advance(pos);
                    let fast = mf.best_match(pos);
                    let slow = mf.candidates(pos, 1).into_iter().next();
                    assert_eq!(fast, slow, "divergence at pos {pos}");
                }
            }
        }
    }

    #[test]
    fn finds_an_obvious_repeat() {
        let data = b"ABCDEFGHABCDEFGHABCDEFGH".to_vec();
        let mf = primed(&data, 0, 8, cfg_fast());
        let m = mf.best_match(8).expect("expected a match at pos 8");
        assert_eq!(m.offset, 8);
        assert_eq!(m.len, 16, "16 bytes remain and all of them repeat");
        assert!(
            copy_is_faithful(&data, 8, m),
            "match does not reproduce the input"
        );
    }

    #[test]
    fn overlapping_repeat_works() {
        // "aaaa...": an offset-1 match extends *past* the candidate position, which is RLE.
        // `compare` must stay byte-wise here because an 8-byte load at `a + i` would read
        // bytes that the match is in the middle of producing.
        let data = vec![b'a'; 200];
        let mf = primed(&data, 0, 1, cfg_fast());
        let m = mf.best_match(1).expect("RLE run should match");
        assert_eq!(m.offset, 1);
        assert_eq!(m.len, 199, "everything to the end of the input");
        assert!(
            copy_is_faithful(&data, 1, m),
            "RLE match does not reproduce the input"
        );
    }

    #[test]
    fn matches_can_reach_into_the_dictionary() {
        // The input must *not* repeat internally, or the expected length is ambiguous
        // (the matcher would legitimately find a longer match inside the input itself and
        // the test would be asserting a number derived from the input's own redundancy).
        let dict = b"the quick brown fox ";
        let input = b"the quick brown fox jumps over the lazy dog";
        let mut buf = dict.to_vec();
        buf.extend_from_slice(input);
        let dlen = dict.len();
        let mf = primed(&buf, dlen, dlen, cfg_fast());

        let m = mf.best_match(dlen).expect("dict match");
        assert_eq!(
            m.offset as usize, dlen,
            "should reach all the way back into the dictionary"
        );
        assert_eq!(
            m.len as usize,
            dict.len(),
            "the dictionary content, and no more"
        );
        assert!(
            copy_is_faithful(&buf, dlen, m),
            "dictionary match does not reproduce the input"
        );
        // And the byte just past the dictionary match really is different, i.e. the match
        // is not accidentally too short.
        assert_ne!(buf[dlen + dict.len()], buf[dict.len()]);
    }

    #[test]
    fn no_match_on_random_data() {
        let mut x: u32 = 1;
        let data: Vec<u8> = (0..50000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        // `no_match_on_random_data` is the one test that wants a *populated* table: an
        // empty table answers `None` for everything and the assertion would be vacuous.
        let mut mf = MatchFinder::new(&data, 0, data.len(), cfg_fast());
        for p in 0..data.len() - 8 {
            mf.advance(p);
            if p % 97 != 0 {
                continue;
            }
            assert!(
                mf.best_match(p).is_none(),
                "random data should not match at {p}"
            );
        }
    }

    #[test]
    fn multihash_finds_repeats_and_reports_no_false_positives() {
        // Periodic input with a modest window: every table must agree on the
        // repeat, and every reported candidate must reproduce the input.
        let data = b"abcdefgh".repeat(200);
        let mut cfg = cfg_fast();
        cfg.parse = Parse::MultiHash;
        cfg.hash_count = 2;
        cfg.depth = 24;
        cfg.chain3 = true;
        let pos = 800;
        let mut mf = MultiHashMatchFinder::new(&data, 0, data.len(), cfg);
        for p in 0..pos {
            mf.advance(p);
        }
        let c = mf.candidates(pos, 0);
        assert!(!c.is_empty(), "multi-hash found nothing on periodic data");
        for m in &c {
            assert!(copy_is_faithful(&data, pos, *m), "bogus candidate {m:?}");
        }
        // Random data: populated tables must still answer `None`.
        let mut x: u32 = 1;
        let rnd: Vec<u8> = (0..20000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        let mut mf2 = MultiHashMatchFinder::new(&rnd, 0, rnd.len(), cfg);
        for p in 0..rnd.len() - 8 {
            mf2.advance(p);
            if p % 97 != 0 {
                continue;
            }
            assert!(
                mf2.best_match(p).is_none(),
                "random data should not match at {p}"
            );
        }
    }

    #[test]
    fn candidates_are_sorted_and_deduped() {
        // Repeated 8-byte blocks give a long hash chain of *distinct* offsets, which is
        // what makes the ordering observable. Two things had to be got right here:
        //
        // * `cfg_fast` at level 0 has `depth == 1` and `chain3 == false`, so it would
        //   return a single candidate and make every assertion below vacuous.
        // * The probe must not sit in the last 8 bytes. `hash` has two paths — an 8-byte
        //   fast load and a short-key fallback for the tail — and a tail position hashed
        //   by the fallback can never link to an interior position hashed by the fast
        //   path, because the two produce different keys for the same bytes.
        let mut cfg = cfg_fast();
        cfg.depth = 24;
        cfg.chain3 = true;
        let data = b"abcdefgh".repeat(200);
        let pos = 800; // 8-aligned, with 800 bytes of tail
        let mf = primed(&data, 0, pos, cfg);
        let c = mf.candidates(pos, 0);

        assert!(c.len() >= 4, "expected a real candidate list, got {c:?}");
        for m in &c {
            assert!(copy_is_faithful(&data, pos, *m), "bogus candidate {m:?}");
        }
        for w in c.windows(2) {
            // Longest first; ties broken toward the newer (smaller) offset. Every
            // same-key candidate here has the same length, so the tie-break is what the
            // ordering check is really about.
            assert!(
                w[0].len > w[1].len || w[0].offset < w[1].offset,
                "not sorted longest-first / ties not toward the smaller offset: {c:?}"
            );
        }
        let mut offsets: Vec<u32> = c.iter().map(|m| m.offset).collect();
        let before = offsets.len();
        offsets.sort_unstable();
        offsets.dedup();
        assert_eq!(offsets.len(), before, "duplicate offsets in {c:?}");
        // `best_match` is just the head of the same sorted list.
        assert_eq!(
            mf.best_match(pos).map(|m| (m.offset, m.len)),
            c.first().map(|m| (m.offset, m.len))
        );
    }

    #[test]
    fn match_is_never_longer_than_remaining_input() {
        let mut data = b"0123456789".to_vec();
        data.extend_from_slice(b"0123456789");
        let end = data.len() - 3; // pretend the input stops early
        let mut mf = MatchFinder::new(&data, 0, end, cfg_fast());
        for p in 0..end {
            mf.advance(p);
            if !p.is_multiple_of(3) {
                continue;
            }
            if let Some(m) = mf.best_match(p) {
                assert!(
                    p + m.len as usize <= end,
                    "match overruns data end: {m:?} at {p}"
                );
                assert!(
                    copy_is_faithful(&data[..], p, m),
                    "match does not reproduce the input"
                );
            }
        }
    }

    #[test]
    fn window_limit_is_enforced() {
        let mut cfg = cfg_fast();
        cfg.window = 16;
        let mut data = b"XY".to_vec();
        for _ in 0..40 {
            data.extend_from_slice(b"XY");
        }
        let mut mf = MatchFinder::new(&data, 0, data.len(), cfg);
        for p in 0..data.len() {
            mf.advance(p);
            if p % 7 != 0 {
                continue;
            }
            if let Some(m) = mf.best_match(p) {
                assert!(m.offset <= 16, "offset {} exceeds window", m.offset);
            }
        }
    }

    /// The bug that motivated splitting `mask` from `chain_mask`: `chain` is indexed by
    /// *position*, so its period must cover the match window. It used to be indexed by
    /// `& self.mask` — the 15-bit *hash* mask — so every pair of positions 32 KiB apart
    /// shared a slot and the later insert silently overwrote the earlier one's link to its
    /// predecessor. The damage only shows up past 32 KiB, which is why no test built on a
    /// toy input could ever catch it.
    #[test]
    fn chain_slots_are_not_shared_by_live_positions() {
        let mut cfg = cfg_fast();
        cfg.window = 1 << 16;
        cfg.hash_bits = 12; // a shared mask would alias every 4 KiB
        let n = cfg.window as usize * 2;
        let data: Vec<u8> = (0..n).map(|i| (i as u8).wrapping_mul(31)).collect();

        let mf = MatchFinder::new(&data, 0, n, cfg);
        let period = mf.chain_mask + 1;
        assert!(
            period > (1 << cfg.hash_bits),
            "chain period {period} must exceed the hash period"
        );
        assert!(
            period >= cfg.window as usize,
            "chain period {period} must cover the window"
        );

        let occupied: std::collections::HashSet<usize> =
            (0..n).map(|p| p & mf.chain_mask).collect();
        assert_eq!(
            occupied.len(),
            n.min(period),
            "live positions alias in the chain table"
        );
    }

    /// The behavioural half of the same bug, and the one that actually cost ratio.
    ///
    /// Minimal shape the shared mask actually breaks: two positions carrying the *same*
    /// 8-byte hash key, the newer followed by a short run, the older followed by a long
    /// run, and a probe whose content matches the long run. Correct behaviour reaches the
    /// older position by following the newer position's chain link, and reports the long
    /// length. With a shared mask that link is destroyed by an unrelated position inserted
    /// in between, the walk dead-ends at the short match, and the older — much better —
    /// candidate is never even seen.
    #[test]
    fn chain_links_survive_positions_more_than_one_hash_period_apart() {
        let key = b"ABCDEFGH";
        let q = 100_000usize; // key + 'x' * 200  — the long source
        let r = 200_000usize; // key + 'x' * 5    — the short source, same hash key as `q`
        let pos = 260_000usize; // probe: key + 'x' * 200, byte-identical to `q`'s run
        let end = pos + key.len() + 200;

        // High-entropy filler, so hash collisions between filler positions are harmless: a
        // colliding candidate dies in `compare` on the first byte and costs one step of
        // `depth` and nothing else. That keeps the number of junk steps between `r` and
        // `q` at ~2, far below `depth`, without making the test flaky.
        let mut x: u32 = 0x1234_5678;
        let mut data: Vec<u8> = (0..end)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        for (at, run) in [(q, 200usize), (r, 5), (pos, 200)] {
            data[at..at + key.len()].copy_from_slice(key);
            data[at + key.len()..at + key.len() + run].fill(b'x');
        }
        // Sanity: the two sources really do share a hash key, or the test proves nothing.
        assert_eq!(&data[q..q + 8], &data[r..r + 8]);

        let mut cfg = cfg_fast();
        cfg.hash_bits = 15;
        cfg.depth = 64;
        cfg.chain3 = false;
        let mut mf = MatchFinder::new(&data, 0, end, cfg);
        assert!(
            mf.chain_mask + 1 > (1 << cfg.hash_bits),
            "chain period {} must exceed the {}-bit hash period",
            mf.chain_mask + 1,
            cfg.hash_bits
        );
        for p in 0..pos {
            mf.advance(p);
        }

        let c = mf.candidates(pos, 0);
        // The older, longer source is the whole point: reaching it requires the `r -> q`
        // link to have survived.
        let best = mf.best_match(pos).expect("probe should match");
        assert_eq!(
            best.offset as usize,
            pos - q,
            "expected the older long source"
        );
        assert_eq!(
            best.len as usize,
            key.len() + 200,
            "expected the full long run"
        );
        assert!(
            copy_is_faithful(&data, pos, best),
            "long match does not reproduce the input"
        );
        // The newer, shorter source is a legitimate candidate too and must still be listed.
        assert!(
            c.iter()
                .any(|m| m.offset as usize == pos - r && m.len as usize == key.len() + 5),
            "short source missing from {c:?}"
        );
    }
}
