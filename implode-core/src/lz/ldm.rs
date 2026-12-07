use crate::lz::matcher::Match;

const DEFAULT_BITS: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LdmConfig {
    pub enabled: bool,
    pub min_match: u32,
    pub window: u32,
    pub step: u32,
    pub hash_bits: u32,
    pub key_len: usize,
}

impl LdmConfig {
    pub const OFF: LdmConfig = LdmConfig {
        enabled: false,
        min_match: 0,
        window: 0,
        step: 1,
        hash_bits: DEFAULT_BITS,
        key_len: 8,
    };

    pub fn for_mode(mode: crate::Mode, level: u8) -> LdmConfig {
        let l = (level.min(9) as u32).min(9);
        match mode {
            crate::Mode::Fast => LdmConfig {
                enabled: false,
                min_match: 64,
                window: 64 << 20,
                step: 8,
                hash_bits: 18,
                key_len: 8,
            },
            crate::Mode::Balanced | crate::Mode::Neutron | crate::Mode::BytePlane4 => LdmConfig {
                enabled: true,
                min_match: 32 + l * 8,
                window: 64 << 20,
                step: 2,
                hash_bits: DEFAULT_BITS,
                key_len: 8,
            },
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

    pub const SIZE_THRESHOLD: usize = 8 << 20;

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

pub struct Ldm<'a> {
    data: &'a [u8],
    start: usize,
    end: usize,
    table: Vec<u32>,
    high: usize,
    cfg: LdmConfig,
}

impl<'a> Ldm<'a> {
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
        if pos + 1 > self.high {
            self.high = pos + 1;
        }
    }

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
        if self.data[pos..pos + self.cfg.key_len] != self.data[cand..cand + self.cfg.key_len] {
            return None;
        }
        let max_len = (self.end - pos).min(crate::entropy::rans::MAX_MATCH_LEN as usize);
        let len = compare(self.data, pos, cand, max_len);
        if len >= self.cfg.min_match {
            Some(Match {
                offset: off as u32,
                len,
            })
        } else {
            None
        }
    }

    #[inline]
    pub fn advance_to(&mut self, pos: usize) {
        if !self.cfg.enabled {
            return;
        }
        let step = self.cfg.step.max(1) as usize;
        let mut p = self.high.max(pos % step);
        while p < pos {
            self.insert(p);
            p += step;
        }
        if pos > self.high {
            self.high = pos;
        }
    }

    pub fn best_in(&mut self, from: usize, to: usize) -> Option<Match> {
        let mut best: Option<Match> = None;
        for p in from..to {
            self.advance_to(p);
            if let Some(m) = self.find(p) {
                if best.as_ref().is_none_or(|b| m.len > b.len) {
                    best = Some(m);
                }
            }
        }
        best
    }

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
        let m = ldm
            .best_in(150_000, 151_000)
            .expect("a sweep over the second copy must find the repeat");
        assert_eq!(m.offset, 150_000, "the only source is the copy at 0");
        assert_eq!(m.len, crate::entropy::rans::MAX_MATCH_LEN);
    }

    #[test]
    fn a_table_ahead_of_the_probe_finds_nothing() {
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
        assert!(ldm.find(150_000).is_none());
    }
}
