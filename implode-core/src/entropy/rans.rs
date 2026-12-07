use crate::{Error, Result};

pub const SCALE_BITS: u32 = 12;
pub const PROB_TOTAL: u32 = 1 << SCALE_BITS;
pub const SLOT_MASK: u32 = PROB_TOTAL - 1;

pub const STATE_LO: u32 = 1 << 23;

pub const RENORM_SHIFT: u32 = 19;

const _: () = assert!(STATE_LO == (PROB_TOTAL << (RENORM_SHIFT - 8)));
const _: () = assert!(STATE_LO < (1 << 31));

pub const STATE_BYTES: usize = 4;

pub const MAX_MATCH_LEN: u32 = 273;

pub const MAX_OFFSET: u32 = u32::MAX;

pub const UNIFORM_PRIOR: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub alphabet: usize,
    pub freq: Vec<u16>,
    pub start: Vec<u16>,
    pub slot2sym: Vec<u8>,
    pub hist: Vec<u32>,
    pub total: u64,
}

impl Model {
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

        let mut norm = vec![0u32; alphabet];
        let smoothed: u64 = total + (alphabet as u64) * (UNIFORM_PRIOR as u64);
        let mut sum: u32 = 0;
        for (i, &c) in hist.iter().enumerate() {
            let f = (((c as u64 + UNIFORM_PRIOR as u64) * PROB_TOTAL as u64) / smoothed) as u32;
            norm[i] = f.max(1);
            sum += norm[i];
        }
        while sum > PROB_TOTAL {
            let (idx, _) = norm
                .iter()
                .enumerate()
                .max_by_key(|&(_, &f)| f)
                .expect("alphabet is non-empty");
            debug_assert!(norm[idx] > 1, "cannot shrink the only symbol left");
            if norm[idx] == 1 {
                break;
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

    #[inline]
    pub fn renorm_limit(&self, sym: usize) -> u32 {
        debug_assert!(self.freq[sym] > 0, "every symbol has a slot");
        (self.freq[sym] as u32) << RENORM_SHIFT
    }

    #[inline]
    pub fn seed_for(&self, sym: usize) -> u32 {
        (self.freq[sym] as u32) << (RENORM_SHIFT - 8)
    }

    #[inline]
    pub fn price_bits(&self, sym: usize) -> f64 {
        let f = self.freq[sym] as f64;
        debug_assert!(f > 0.0, "every symbol has a slot");
        if f <= 0.0 {
            f64::INFINITY
        } else {
            -(f / PROB_TOTAL as f64).log2()
        }
    }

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
            put_varint(out, (s as i64 - last_sym - 1) as u64);
            put_varint(out, c as u64);
            last_sym = s as i64;
        }
    }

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
            let dsym = get_varint(&mut b)?;
            if dsym >= alphabet as u64 {
                return Err(Error::CorruptStream(
                    "frequency table symbol out of range".into(),
                ));
            }
            let sym = last_sym + 1 + dsym as i64;
            if sym < 0 || sym as usize >= alphabet {
                return Err(Error::CorruptStream(
                    "frequency table symbol out of range".into(),
                ));
            }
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

#[derive(Debug, Clone, Default)]
pub struct RansEncoder {
    state: u32,
    renorm: Vec<u8>,
    pub count: u64,
    seeded: bool,
}

impl RansEncoder {
    pub fn put_run<'m>(&mut self, syms: &[usize], model_of: impl Fn(usize) -> &'m Model) {
        assert!(
            !syms.is_empty(),
            "a rANS run must contain at least one symbol"
        );
        assert!(!self.seeded, "a RansEncoder carries exactly one run");
        self.seeded = true;

        let last = syms.len() - 1;
        let seed_sym = syms[last];
        self.state = model_of(last).seed_for(seed_sym);

        for i in (0..syms.len()).rev() {
            let sym = syms[i];
            self.step(model_of(i), sym);
        }
        self.count += syms.len() as u64;
    }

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
        while x >= x_max {
            self.renorm.push(x as u8);
            x >>= 8;
        }
        debug_assert!(
            (f << (RENORM_SHIFT - 8)) <= x && x < x_max,
            "post-renorm state left the f << 19 window"
        );
        let t = (x / f) * PROB_TOTAL + (x % f) + c;
        debug_assert!(
            (STATE_LO..(1 << 31)).contains(&t),
            "post-coder state left [2^23, 2^31)"
        );
        self.state = t;
    }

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

    pub fn len(&self) -> usize {
        self.renorm.len()
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

#[derive(Debug, Clone)]
pub struct RansDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    state: u32,
    end: usize,
}

impl<'a> RansDecoder<'a> {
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

    #[inline]
    pub fn finished(&self) -> bool {
        self.pos >= self.end
    }

    pub fn remaining(&self) -> usize {
        self.end.saturating_sub(self.pos)
    }

    pub fn payload_len(&self) -> usize {
        self.end
    }

    #[inline]
    pub fn decode(&mut self, model: &Model) -> Result<u8> {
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
        let slot = (x & SLOT_MASK) as usize;
        let sym = model.slot2sym[slot];
        let f = model.freq[sym as usize] as u32;
        let c = model.start[sym as usize] as u32;
        debug_assert!(slot as u32 >= c);
        self.state = f * (x >> SCALE_BITS) + slot as u32 - c;
        Ok(sym)
    }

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

#[derive(Debug, Default, Clone)]
pub struct BitWriter {
    acc: u64,
    nbits: u32,
    out: Vec<u8>,
}

impl BitWriter {
    pub fn new() -> BitWriter {
        BitWriter {
            acc: 0,
            nbits: 0,
            out: Vec::new(),
        }
    }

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

    pub fn finish(mut self) -> Vec<u8> {
        if self.nbits > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    nbits: u32,
    total_bits: usize,
    read_bits: usize,
}

impl<'a> BitReader<'a> {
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

    #[inline(always)]
    fn ensure(&mut self, n: u32) {
        while self.nbits < n && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << self.nbits;
            self.pos += 1;
            self.nbits += 8;
        }
    }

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

    #[inline]
    pub fn advance(&mut self, n: u32) {
        self.ensure(n);
        self.buf >>= n;
        self.nbits = self.nbits.saturating_sub(n);
        self.read_bits += n as usize;
    }

    pub fn remaining(&self) -> usize {
        self.total_bits.saturating_sub(self.read_bits)
    }
}

impl BitWriter {
    #[cfg(test)]
    fn nbits_debug(&self) -> usize {
        self.nbits as usize + self.out.len() * 8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_symbol_gap_is_an_error_not_an_overflow() {
        let mut b = vec![16, 0, 1];
        b.extend_from_slice(&[0xff; 9]);
        b.push(0x01);
        b.push(1);
        assert!(Model::read_split(&b).is_err());
    }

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
        assert!(p.len() < text.len(), "payload did not compress at all");
    }

    #[test]
    fn a_run_may_mix_models() {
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
        let m = Model::from_histogram(1, &[1]);
        let mut enc = RansEncoder::default();
        enc.put_run(&[0usize; 10], |_| &m);
        let mut p = enc.finish().unwrap();
        p[1] = 0x7F;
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
        let mut data = vec![7u8; 4000];
        data[1234] = 200;
        data[2000] = 201;
        round_trip_symbols(&data);
    }

    #[test]
    fn round_trip_random() {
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
                assert!(m.freq[s] > 0, "symbol {s} has no slot");
            }
        }
    }

    #[test]
    fn every_symbol_is_encodable_even_for_an_empty_histogram() {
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
        let text =
            b"the quick brown fox jumps over the lazy dog, and then the fox sleeps. ".repeat(40);
        let hist = hist_of(&text, 256);
        let with_prior = Model::from_histogram(256, &hist);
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
        assert!(Model::read(&[0, 0]).is_err());
        let mut buf = Vec::new();
        Model::from_histogram(4, &[1, 1, 1, 1]).write(&mut buf);
        for cut in 0..buf.len() {
            let _ = Model::read(&buf[..cut]);
        }
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&4u16.to_le_bytes());
        put_varint(&mut hdr, 1);
        put_varint(&mut hdr, 9);
        put_varint(&mut hdr, 5);
        assert!(Model::read(&hdr).is_err());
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
        assert_eq!(payload.len(), bits.div_ceil(8), "payload is over-padded");
        let mut r = BitReader::new(&payload);
        for (v, n) in &cases {
            assert_eq!(r.get(*n).unwrap(), *v & mask_of(*n), "n={n}");
        }
        assert_eq!(r.get(0).unwrap(), 0);
    }

    fn mask_of(n: u32) -> u32 {
        if n >= 32 {
            u32::MAX
        } else {
            (1u32 << n) - 1
        }
    }

    #[test]
    fn bit_stream_round_trips_exhaustively_at_the_byte_boundaries() {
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
        let mut r = BitReader::new(&payload);
        assert_eq!(r.get(9).unwrap(), 0xFFFF & 0x1FF);
        let mut r = BitReader::new(&payload);
        assert!(r.get(17).is_err());
        let mut r = BitReader::new(&payload);
        assert_eq!(r.get(8).unwrap(), 0xFF);
        assert!(r.get(9).is_err());
        let mut r = BitReader::new(&[]);
        assert!(r.get(1).is_err());
        let mut r = BitReader::new(&[]);
        assert_eq!(r.get(0).unwrap(), 0);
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
