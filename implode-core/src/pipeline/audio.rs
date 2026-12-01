//! Audio pipeline — a stub, but the only stub that contributes something.
//!
//! # What v0.1 does
//!
//! `preprocess` and `postprocess` are the identity, and the real work is in
//! [`ContentPipeline::prefilter`]: this pipeline asks for the byte-delta filter when
//! [`best_delta_distance`] says the transform will pay for itself. That is not an audio
//! codec, but a byte delta against a smooth sample stream is the single highest-value
//! piece of the real one, and it is *already built* (`filters`), so this stub exercises
//! the filter plumbing end to end against a non-trivial transform instead of asserting
//! that two `to_vec()` calls are inverses.
//!
//! For the *already encoded* formats (mp3, flac, opus, ogg) routing selects passthrough
//! and none of this runs at all — see [`crate::routing`].
//!
//! # TODO(vNext): specialised audio pipeline
//!
//! 1. **Sample layout.** Parse the WAV/PCM header, deinterleave to planar, and record the
//!    layout in a `PIPELINE` TLV so the decoder can invert it.
//! 2. **Prediction per plane.** A higher order predictor (or a small LPC/SLP filter) beats
//!    a byte delta by a wide margin on speech and music.
//! 3. **Lossy.** [`LossyParams::sample_rate_target`] and
//!    [`LossyParams::bit_depth_target`] drive transparent resampling and requantisation,
//!    plus a real perceptual model (band masks) on top.

use crate::filters::{best_delta_distance, Filter};
use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

/// Distances the delta filter estimator considers.
///
/// A byte delta is the right first move for sample streams whose layout is a small
/// multiple of the sample size, so the candidates are all the plausible strides up to
/// 64 bytes. Keeping the set small matters: the estimator runs over a sample of the data
/// and this is on the hot path.
pub const DELTA_CANDIDATES: &[usize] = &[1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64];

/// Inputs shorter than this never get a prefilter.
///
/// Below roughly a kilobyte there is not enough data to sample the estimator against, and
/// a filter that cannot pay for its own one-byte descriptor is not worth it.
pub const MIN_PREFILTER_INPUT: usize = 1024;

/// Delta-filtering audio pipeline. See the module docs.
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioPipeline {
    /// Encoder level within the selected mode, 0..=9. Unused by the stub.
    pub level: u8,
}

impl AudioPipeline {
    /// A pipeline at the given level within a mode.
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
        // The delta is undone by the shared chunk layer from the descriptor in the chunk
        // payload, not here — see the `prefilter` docs on the trait for why.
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

    /// 16-bit signed mono with a smooth low frequency component — the case a byte delta is
    /// made for.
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
