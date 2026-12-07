use crate::filters::{best_delta_distance, Filter};
use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

pub const DELTA_CANDIDATES: &[usize] = &[1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64];

pub const MIN_PREFILTER_INPUT: usize = 1024;

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioPipeline {
    pub level: u8,
}

impl AudioPipeline {
    pub fn new(level: u8) -> Self {
        AudioPipeline {
            level: level.min(9),
        }
    }
}

impl ContentPipeline for AudioPipeline {
    fn name(&self) -> &'static str {
        "audio/v0-delta"
    }

    fn preprocess<'a>(
        &self,
        data: &'a [u8],
        _mode: Mode,
        _lossy: Option<LossyParams>,
    ) -> Result<std::borrow::Cow<'a, [u8]>> {
        Ok(std::borrow::Cow::Borrowed(data))
    }

    fn postprocess(&self, data: Vec<u8>) -> Result<Vec<u8>> {
        Ok(data)
    }

    fn prefilter(&self, data: &[u8]) -> Filter {
        if data.len() < MIN_PREFILTER_INPUT {
            return Filter::None;
        }
        let d = best_delta_distance(data, DELTA_CANDIDATES);
        if d <= 1 {
            Filter::None
        } else {
            Filter::Delta(d as u32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm_ramp(n: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(n * 2);
        let mut x: i32 = 0;
        for _ in 0..n {
            x = x.wrapping_add(197);
            v.extend_from_slice(&(x >> 16).to_le_bytes());
        }
        v
    }

    #[test]
    fn prefilter_is_the_identity_when_it_cannot_pay() {
        let p = AudioPipeline::new(0);
        assert_eq!(p.prefilter(&pcm_ramp(4)), Filter::None);
        assert_eq!(p.prefilter(&[]), Filter::None);
    }

    #[test]
    fn prefilter_decides_from_the_bytes_alone() {
        let p = AudioPipeline::new(0);
        let data = pcm_ramp(8192);
        let a = p.prefilter(&data);
        let b = p.prefilter(&data);
        assert_eq!(
            a, b,
            "the choice must be reproducible without the encoder's state"
        );
    }

    #[test]
    fn the_chosen_filter_is_its_own_inverse() {
        let p = AudioPipeline::new(0);
        let data = pcm_ramp(8192);
        let f = p.prefilter(&data);
        assert_eq!(f.undo(&f.apply(&data)).unwrap(), data);
    }

    #[test]
    fn preprocess_and_postprocess_are_inverses() {
        let p = AudioPipeline::new(0);
        let data = pcm_ramp(4096);
        let pre = p.preprocess(&data, Mode::Balanced, None).unwrap();
        assert_eq!(p.postprocess(pre.to_vec()).unwrap(), data);
    }
}
