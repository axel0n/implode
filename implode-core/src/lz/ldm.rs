//! Long Distance Matching (LDM).
//!
//! The main match finder is deliberately memory-frugal: a 1–64 MiB window and a few
//! kilobytes of hash table. That is exactly wrong for data with structure *further*
//! back than the window: two copies of a 200 KiB block in a 500 MiB dump, a build
//! artefact embedded in a tarball, a log file that repeats its header every day.
//!
//! LDM is a second, much cheaper matcher that runs *first*:
//!
//! * key length is longer (default 8 bytes) so coarse matches are meaningful,
//! * the window is far larger (default: the whole chunk),
//! * there is no chain — one slot per hash holding the most recent position, so a lookup
//!   is a single load, which is what makes checking every position affordable,
//! * only matches of at least [`LdmConfig::min_match`] bytes are accepted, so the noise
//!   it inevitably picks up costs a sequence slot rather than real bytes.
//!
//! Enabled by default in `balanced` and `neutron` above a size threshold
//! (see [`LdmConfig::for_mode`]), because on small inputs the table build and the
//! per-position probes are pure overhead.
//!
//! # The table is a *frontier*, not an index
//!
//! One slot per hash holding a single position cannot answer "where was this key last
//! seen?" for an arbitrary query point — it can only answer it for the *most recently
//! inserted* position. So the contract is a forward-sweep contract: the parse calls
//! [`Ldm::advance_to`]`(pos)` before [`Ldm::find`]`(pos)`, and the slot for `pos`'s key
//! then holds the most recent position strictly before `pos`.
//!
//! Getting this wrong is not a subtle ratio loss, it is a dead feature: a table
//! pre-populated with the whole input returns a candidate *after* the probe for every
//! key that appears more than once, and `find` correctly rejects all of them. LDM then
//! contributes nothing to any file, on any size, and nothing in the output says so.
//!
//! # What the single slot costs
//!
//! Two positions with the same key but different residues in the probe grid collapse to
//! one: a hash collision, or a grid step that skips a residue, loses that candidate
//! outright. Both are *false negatives* — LDM misses a match it could have taken — never
//! false positives, because the full `key_len` comparison in `find` gates every candidate.
//! The cost is a bounded fraction of the long matches; the alternative (chains) is exactly
//! the structure the memory-frugal main matcher already has, and duplicating it would buy
//! back a few percent of ratio on long repeats for a second copy of the table.

use crate::lz::matcher::Match;

/// Default number of hash buckets (power of two).
const DEFAULT_BITS: u32 = 20;

/// LDM tunables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LdmConfig {
    /// Whether LDM runs at all.
    pub enabled: bool,
    /// Minimum length of an LDM match.
    pub min_match: u32,
    /// Maximum distance an LDM match may span.
    pub window: u32,
    /// Number of positions inserted between probes.
    pub step: u32,
    /// Number of hash buckets, as a power of two.
    pub hash_bits: u32,
    /// Key length in bytes.
    pub key_len: usize,
}

impl LdmConfig {
    /// Off.
    pub const OFF: LdmConfig = LdmConfig {
        enabled: false,
        min_match: 0,
        window: 0,
        step: 1,
        hash_bits: DEFAULT_BITS,
        key_len: 8,
    };

    /// LDM defaults for a mode.
    ///
    /// `total` is the size of the data being compressed, which is why LDM is disabled
    /// below [`LdmConfig::SIZE_THRESHOLD`]: the table build alone costs more than the
    /// matches are worth on anything under a few megabytes.
    pub fn for_mode(mode: crate::Mode, level: u8) -> LdmConfig {
        let l = (level.min(9) as u32).min(9);
        // The size threshold lives in `resolve`, so that the "under 8 MiB means no LDM"
        // rule is stated exactly once. `DECISIONS.md` records the measurement.
        match mode {
            crate::Mode::Fast => LdmConfig {
                // Fast mode skips LDM: its whole promise is speed, and LDM costs a
                // probe per `step` bytes.
                enabled: false,
                min_match: 64,
                window: 64 << 20,
                step: 8,
                hash_bits: 18,
                key_len: 8,
            },
            crate::Mode::Balanced
            | crate::Mode::Neutron
            | crate::Mode::PhotonStreaming
            | crate::Mode::PhotonBrowsing
            | crate::Mode::BytePlane4 => LdmConfig {
                enabled: true,
                min_match: 32 + l * 8,
                window: 64 << 20,
                step: 2,
                hash_bits: DEFAULT_BITS,
                key_len: 8,
            },
            // Hadron's default L2 must reproduce the measured 64-byte floor.
            crate::Mode::Hadron => LdmConfig {
                enabled: true,
                min_match: 32 + (l + 2) * 8,
                window: 64 << 20,
                step: 2,
                hash_bits: DEFAULT_BITS,
                key_len: 8,
            },
        }
    }

    /// Inputs smaller than this never get LDM, whatever the mode.
    pub const SIZE_THRESHOLD: usize = 8 << 20;

    /// Final config after applying the size threshold and level.
    pub fn resolve(self, total: usize, level: u8) -> LdmConfig {
        if !self.enabled || total < Self::SIZE_THRESHOLD {
            return LdmConfig::OFF;
        }
        let l = (level.min(9) as u32).min(9);
        LdmConfig {
            min_match: self.min_match + l * 8,
            ..self
        }
    }
}

/// A single-slot-per-hash long distance matcher.
pub struct Ldm<'a> {
    data: &'a [u8],
    /// Where real input begins (dictionary prefix length).
    start: usize,
    /// Where real input ends.
    end: usize,
    /// Most recent position with this key, `pos + 1`; 0 = empty.
    table: Vec<u32>,
    /// Highest position inserted so far (exclusive).
    high: usize,
    cfg: LdmConfig,
}

impl<'a> Ldm<'a> {
    /// Build the LDM table over `data[data_start..data_end]`, keeping `data[..data_start]`
    /// (a dictionary) matchable as well.
    ///
    /// Only a short seed prefix is indexed here; [`Ldm::advance_to`] is what moves the
    /// frontier during a parse. See the module docs for why the table is a streaming
    /// structure rather than a fully built index.
    pub fn new(data: &'a [u8], data_start: usize, data_end: usize, cfg: LdmConfig) -> Ldm<'a> {
        let bits = cfg.hash_bits.clamp(10, 24);
        let mut ldm = Ldm {
            data,
            start: data_start,
            end: data_end,
            table: vec![0u32; 1 << bits],
            high: 0,
            cfg,
        };
        ldm.seed();
        ldm
    }

    /// How many bytes of history are indexed before the parse loop takes over.
    ///
    /// Exactly the dictionary, and nothing else. Seeding *into* the input is not possible
    /// with a single slot per hash: the seed's last writer for a key wins, so it stores a
    /// position after the first 64 KiB of probes, and every one of those probes rejects it
    /// as "not before me". The parse's own `advance_to` inserts the input prefix in
    /// frontier order, which is the only order a one-slot table can hold.
    fn seed(&mut self) {
        let phase = self.cfg.key_len.saturating_sub(1);
        let mut p = phase;
        while p < self.start {
            self.insert(p);
            p += self.cfg.step.max(1) as usize;
        }
        self.high = self.start.max(phase);
    }

    #[inline]
    fn hash(&self, pos: usize) -> usize {
        let k = &self.data[pos..];
        let n = k.len().min(8);
        let mut h: u64 = 0xcbf29ce484222325;
        // Unaligned 8-byte load when possible: this is the LDM hot path.
        // `read_unaligned` because the match start is an arbitrary byte offset.
        if n >= 8 {
            let v = unsafe { k.as_ptr().cast::<u64>().read_unaligned() };
            h = (v ^ 0x9e3779b97f4a7c15).wrapping_mul(0x100000001b3);
            h ^= h >> 29;
        } else {
            for &b in &k[..n] {
                h = (h ^ b as u64).wrapping_mul(0x100000001b3);
            }
        }
        (h as usize) & (self.table.len() - 1)
    }

    #[inline]
    fn insert(&mut self, pos: usize) {
        if pos + self.cfg.key_len <= self.end {
            let h = self.hash(pos);
            self.table[h] = (pos + 1) as u32;
        }
        // `high` tracks the frontier, not the table: a position too close to the end to
        // hold a key is still passed over, and `advance_to` must not stall on it.
        if pos + 1 > self.high {
            self.high = pos + 1;
        }
    }

    /// Find a long distance match at `pos`, if any.
    ///
    /// Returns `None` unless a candidate of at least [`LdmConfig::min_match`] bytes is
    /// available within [`LdmConfig::window`].
    pub fn find(&self, pos: usize) -> Option<Match> {
        if !self.cfg.enabled || pos + self.cfg.min_match as usize > self.end {
            return None;
        }
        let v = self.table[self.hash(pos)];
        if v == 0 {
            return None;
        }
        let cand = (v - 1) as usize;
        if cand >= pos {
            return None;
        }
        let off = pos - cand;
        if off > self.cfg.window as usize {
            return None;
        }
        // Cheap reject: the key must agree before we bother measuring the run.
        if self.data[pos..pos + self.cfg.key_len] != self.data[cand..cand + self.cfg.key_len] {
            return None;
        }
        let max_len = (self.end - pos).min(crate::entropy::rans::MAX_MATCH_LEN as usize);
        let len = compare(&self.data, pos, cand, max_len);
        if len >= self.cfg.min_match {
            Some(Match {
                offset: off as u32,
                len,
            })
        } else {
            None
        }
    }

    /// Index positions in `[from, to)` that the parse loop has just consumed.
    ///
    /// This is what makes `find(pos)` meaningful: after it, every grid position below
    /// `pos` is in the table, so a slot holds the most recent position before `pos`.
    #[inline]
    pub fn advance_to(&mut self, pos: usize) {
        if !self.cfg.enabled {
            return;
        }
        let step = self.cfg.step.max(1) as usize;
        // Index every position in `(high, pos]` that the probe grid has not seen. Using
        // `>= high` rather than the grid keeps this correct for any `step`.
        let mut p = self.high.max(pos % step);
        while p < pos {
            self.insert(p);
            p += step;
        }
        if pos > self.high {
            self.high = pos;
        }
    }

    /// Longest LDM match found anywhere in `from..to`, for tests and for callers that
    /// want to know whether the matcher is earning its cost without walking the parse.
    pub fn best_in(&mut self, from: usize, to: usize) -> Option<Match> {
        let mut best: Option<Match> = None;
        for p in from..to {
            self.advance_to(p);
            if let Some(m) = self.find(p) {
                if best.as_ref().map_or(true, |b| m.len > b.len) {
                    best = Some(m);
                }
            }
        }
        best
    }

    /// LDM is only worth running when the data is big enough and there is a reason to
    /// believe there is long range structure. The cheap version of that guess: is the
    /// first `key_len` bytes of the input repeated anywhere in the first megabyte?
    pub fn looks_promising(&self) -> bool {
        if !self.cfg.enabled {
            return false;
        }
        let n = self.cfg.key_len;
        if self.end.saturating_sub(self.start) < n * 2 {
            return false;
        }
        let probe = &self.data[self.start..self.start + n];
        let limit = (self.start + (1 << 20)).min(self.end - n);
        self.data[self.start + n..limit]
            .windows(n)
            .any(|w| w == probe)
    }
}

/// Byte-exact match length of `data[a..]` and `data[b..]`, capped at `limit`.
#[inline]
fn compare(data: &[u8], a: usize, b: usize, limit: usize) -> u32 {
    let n = limit.min(data.len() - a);
    if b >= a || data.len() - b < n {
        return 0;
    }
    let mut i = 0usize;
    while i + 8 <= n {
        let x = unsafe { data.as_ptr().add(a + i).cast::<u64>().read_unaligned() };
        let y = unsafe { data.as_ptr().add(b + i).cast::<u64>().read_unaligned() };
        if x != y {
            return (i + ((x ^ y).trailing_zeros() >> 3) as usize) as u32;
        }
        i += 8;
    }
    while i < n {
        if data[a + i] != data[b + i] {
            return i as u32;
        }
        i += 1;
    }
    n as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes that do not repeat. A plain LCG's *top byte* cycles in a few hundred steps,
    /// which is short enough to hand LDM a bogus short match and make a test lie.
    fn noise(n: usize) -> Vec<u8> {
        (0..n as u64)
            .map(|i| {
                let mut z = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                (z >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn finds_a_long_distance_repeat() {
        let block = noise(50_000);
        let mut data = vec![0u8; 200_000];
        data[..50_000].copy_from_slice(&block);
        data[150_000..200_000].copy_from_slice(&block);

        let cfg = LdmConfig {
            min_match: 64,
            ..LdmConfig::for_mode(crate::Mode::Neutron, 0)
        };
        let mut ldm = Ldm::new(&data, 0, data.len(), cfg);
        // A single-slot table can lose the right candidate to a hash collision or a grid
        // residue, so the assertion is that a *sweep* finds it — which is what a parse
        // does — rather than that one arbitrary probe succeeds.
        let m = ldm
            .best_in(150_000, 151_000)
            .expect("a sweep over the second copy must find the repeat");
        assert_eq!(m.offset, 150_000, "the only source is the copy at 0");
        // 273 is `MAX_MATCH_LEN`: a single token cannot describe a longer run, so the
        // matcher reports the cap and the parse loops. Asserting 50_000 here would be
        // asserting a length the format cannot express.
        assert_eq!(m.len, crate::entropy::rans::MAX_MATCH_LEN);
    }

    #[test]
    fn a_table_ahead_of_the_probe_finds_nothing() {
        // The regression this design exists to prevent: a table holding the *most recent*
        // position for every key returns a candidate after the probe for any key that
        // appears twice, so LDM silently contributes nothing, on any file, forever.
        let block = noise(40_000);
        let mut data = vec![0u8; 100_000];
        data[..40_000].copy_from_slice(&block);
        data[60_000..100_000].copy_from_slice(&block);
        let cfg = LdmConfig {
            min_match: 64,
            step: 1,
            ..LdmConfig::for_mode(crate::Mode::Neutron, 0)
        };
        let mut ldm = Ldm::new(&data, 0, data.len(), cfg);
        // Nothing has been indexed yet, so a probe has no history and must say so rather
        // than invent one.
        assert!(
            ldm.find(90_000).is_none(),
            "probing past the frontier must not invent a candidate"
        );
        assert!(
            ldm.best_in(60_000, 61_000).is_some(),
            "advancing the frontier must make the prefix searchable"
        );
        let m = ldm
            .find(90_000)
            .expect("after advance_to the prefix is indexed");
        assert!(m.len >= 200, "got {}", m.len);
    }

    #[test]
    fn short_matches_are_rejected() {
        let data = b"aaaaaaaaaaaaaaaaaaaa".to_vec();
        let cfg = LdmConfig {
            min_match: 64,
            ..LdmConfig::for_mode(crate::Mode::Neutron, 0)
        };
        let mut ldm = Ldm::new(&data, 0, data.len(), cfg);
        ldm.advance_to(10);
        assert!(ldm.find(10).is_none(), "20 bytes is below min_match 64");
    }

    #[test]
    fn disabled_config_finds_nothing() {
        let mut data = vec![7u8; 100_000];
        let (head, tail) = data.split_at_mut(50_000);
        tail.copy_from_slice(head);
        let mut ldm = Ldm::new(&data, 0, data.len(), LdmConfig::OFF);
        ldm.advance_to(60_000);
        assert!(ldm.find(60_000).is_none());
    }

    #[test]
    fn size_threshold_disables_ldm() {
        let cfg = LdmConfig::for_mode(crate::Mode::Balanced, 0);
        assert!(
            !cfg.resolve(1 << 20, 0).enabled,
            "1 MiB should be below the threshold"
        );
        assert!(cfg.resolve(16 << 20, 0).enabled, "16 MiB should enable LDM");
        // Fast mode never enables it.
        assert!(
            !LdmConfig::for_mode(crate::Mode::Fast, 0)
                .resolve(64 << 20, 0)
                .enabled
        );
    }

    #[test]
    fn advance_keeps_the_table_fresh() {
        let mut data = vec![0u8; 300_000];
        for i in 0..300_000u32 {
            data[i as usize] = (i % 97) as u8;
        }
        let cfg = LdmConfig {
            min_match: 48,
            step: 4,
            ..LdmConfig::for_mode(crate::Mode::Neutron, 0)
        };
        let mut ldm = Ldm::new(&data, 0, data.len(), cfg);
        // Walk the frontier the way a parse does, and check a match is available all along
        // it rather than only where the data happens to be sampled.
        for probe in (60_000..300_000).step_by(5_000) {
            ldm.advance_to(probe);
            assert!(
                ldm.best_in(probe, probe + 256).is_some(),
                "no long match at {probe} after advancing the frontier there"
            );
        }
    }

    #[test]
    fn window_limit_is_enforced() {
        let block = noise(50_000);
        let mut data = vec![0u8; 200_000];
        data[..50_000].copy_from_slice(&block);
        data[150_000..200_000].copy_from_slice(&block);
        let cfg = LdmConfig {
            min_match: 32,
            window: 1000,
            ..LdmConfig::for_mode(crate::Mode::Balanced, 0)
        };
        let mut ldm = Ldm::new(&data, 0, data.len(), cfg);
        ldm.advance_to(150_000);
        // The only source is 150_000 back, which is far outside the 1000 byte window.
        assert!(ldm.find(150_000).is_none());
    }
}
