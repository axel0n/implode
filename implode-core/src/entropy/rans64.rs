use crate::entropy::rans::Model;
use crate::{Error, Result};

pub const SCALE_BITS: u32 = 12;
pub const L: u64 = 1 << SCALE_BITS;
pub const RANS_L: u64 = 1 << 31;
pub const UNIT_BITS: u32 = 16;
pub const UNIT_BYTES: usize = 2;
pub const STATE_BYTES: usize = 8;

#[derive(Debug, Clone)]
pub struct Rans64Encoder {
    x: u64,
    units: Vec<u8>,
}

impl Default for Rans64Encoder {
    fn default() -> Self {
        Rans64Encoder {
            x: RANS_L,
            units: Vec::new(),
        }
    }
}

impl Rans64Encoder {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn put(&mut self, model: &Model, sym: usize) {
        let f = model.freq[sym] as u64;
        debug_assert!(f > 0, "every symbol has a slot");
        let c = model.start[sym] as u64;
        let x_max = ((RANS_L >> SCALE_BITS) << UNIT_BITS) * f;

        let mut x = self.x;
        while x >= x_max {
            self.units.extend_from_slice(&(x as u16).to_le_bytes());
            x >>= UNIT_BITS;
        }
        x = ((x / f) << SCALE_BITS) + (x % f) + c;
        self.x = x;
    }

    pub fn put_run<'m>(&mut self, syms: &[usize], model_of: impl Fn(usize) -> &'m Model) {
        for i in (0..syms.len()).rev() {
            self.put(model_of(i), syms[i]);
        }
    }

    pub fn count(&self) -> usize {
        0
    }

    pub fn finish(self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(STATE_BYTES + self.units.len());
        out.extend_from_slice(&self.x.to_be_bytes());
        let n = self.units.len() / UNIT_BYTES;
        for i in (0..n).rev() {
            out.push(self.units[2 * i]);
            out.push(self.units[2 * i + 1]);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct Rans64Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    x: u64,
}

impl<'a> Rans64Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Result<Rans64Decoder<'a>> {
        if data.len() < STATE_BYTES {
            return Err(Error::CorruptStream(
                "rANS64 payload shorter than its state word".into(),
            ));
        }
        let mut x: u64 = 0;
        for &b in &data[..STATE_BYTES] {
            x = (x << 8) | b as u64;
        }
        Ok(Rans64Decoder {
            data,
            pos: STATE_BYTES,
            x,
        })
    }

    #[inline]
    pub fn get(&mut self, model: &Model) -> Result<u8> {
        let mut x = self.x;
        while x < RANS_L {
            if self.pos + UNIT_BYTES > self.data.len() {
                return Err(Error::CorruptStream(
                    "rANS64 stream truncated during renorm".into(),
                ));
            }
            let u = self.data[self.pos] as u64 | ((self.data[self.pos + 1] as u64) << 8);
            self.pos += UNIT_BYTES;
            x = (x << UNIT_BITS) | u;
        }
        self.x = x;
        let slot = (x & (L - 1)) as usize;
        let sym = model.slot2sym[slot];
        let f = model.freq[sym as usize] as u64;
        let c = model.start[sym as usize] as u64;
        debug_assert!(slot as u64 >= c);
        self.x = f * (x >> SCALE_BITS) + slot as u64 - c;
        Ok(sym)
    }

    #[inline]
    pub fn finished(&self) -> bool {
        self.pos >= self.data.len()
    }

    pub fn expect_end(&self) -> Result<()> {
        if self.pos != self.data.len() {
            return Err(Error::CorruptStream(format!(
                "rANS64 stream not exactly consumed ({} of {} bytes read)",
                self.pos,
                self.data.len()
            )));
        }
        Ok(())
    }
}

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

    fn round_trip(data: &[u8], alphabet: usize) {
        let model = Model::from_histogram(alphabet, &hist_of(data, alphabet));
        let syms: Vec<usize> = data.iter().map(|&b| b as usize).collect();
        let mut enc = Rans64Encoder::new();
        enc.put_run(&syms, |_| &model);
        let payload = enc.finish().unwrap();
        let mut dec = Rans64Decoder::new(&payload).unwrap();
        for &b in data {
            assert_eq!(dec.get(&model).unwrap(), b, "symbol mismatch");
        }
        dec.expect_end().unwrap();
    }

    #[test]
    fn round_trips_uniform() {
        round_trip(&(0..=255u8).collect::<Vec<_>>(), 256);
    }

    #[test]
    fn round_trips_skewed() {
        let mut data = Vec::new();
        for _ in 0..3000 {
            data.push(b'a');
        }
        for _ in 0..500 {
            data.push(b'b');
        }
        for _ in 0..20 {
            data.push(b'c');
        }
        round_trip(&data, 256);
    }

    #[test]
    fn round_trips_repeats_and_pseudorandom() {
        let mut x: u32 = 0x9e3779b9;
        let mut data = Vec::new();
        for i in 0..20_000 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push(if i % 3 == 0 { (x >> 24) as u8 } else { 7 });
        }
        round_trip(&data, 256);
    }

    #[test]
    fn round_trips_small_alphabet() {
        let data: Vec<u8> = (0..5000).map(|i| ((i * 7) % 8) as u8).collect();
        round_trip(&data, 8);
    }
}
