//! 3D / neural model pipeline — a stub that routes to the generic path.
//!
//! # What v0.1 does
//!
//! `preprocess` returns the input unchanged and `postprocess` is the identity, so model
//! files round-trip through the real LZ + rANS stages exactly as a text file would.
//!
//! # Why this one is a no-op and not a byte shuffle
//!
//! It is tempting to reorder float weights here, and it would be wrong for v0.1: weight
//! order is *semantically significant* to a runtime, so any reordering is a lossy
//! transform that cannot be undone by a decoder that only has the bytes back. Worse, it
//! would be a *silent* lossy transform, which is precisely what the `LOSSY` flag exists
//! to prevent. If vNext does reorder, it must do so invertibly (permutation only, and the
//! permutation itself must be stored) and set the flag.
//!
//! # TODO(vNext): specialised model pipeline
//!
//! 1. **Layout awareness.** Parse the container (safetensors, ONNX, GGUF), deinterleave
//!    tensor storage away from the metadata, and record the layout in a `PIPELINE` TLV.
//!    Metadata and weights are wildly different statistical shapes and one model over
//!    both wastes most of the context modelling.
//! 2. **Delta-coded quantisation scales.** A per-channel / per-block scale array against
//!    quantised weights is the single biggest win available for int8/int4 weights, and it
//!    is a *lossless* transform when the scales are stored alongside.
//! 3. **Lossy.** [`LossyParams::precision`] selects
//!    [`crate::Precision::Fp32`] / [`Fp16`] / [`Int8`], already carried in the container.

use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

/// Identity model pipeline. See the module docs.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelPipeline {
    /// Encoder level within the selected mode, 0..=9. Unused by the identity transform.
    pub level: u8,
}

impl ModelPipeline {
    /// A pipeline at the given level within a mode.
    pub fn new(level: u8) -> Self {
        ModelPipeline {
            level: level.min(9),
        }
    }
}

impl ContentPipeline for ModelPipeline {
    fn name(&self) -> &'static str {
        "model/v0-identity"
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_round_trips_even_with_lossy_params() {
        let p = ModelPipeline::new(0);
        // v0.1 is lossless end to end, so lossy params are accepted and ignored rather
        // than silently applied. Silently *applying* them is the thing to avoid.
        let lossy = LossyParams {
            precision: crate::Precision::Int8,
            quality: 50,
            ..Default::default()
        };
        let data = b"f32 weight blob".to_vec();
        let pre = p.preprocess(&data, Mode::Balanced, Some(lossy)).unwrap();
        assert_eq!(pre, data);
        assert_eq!(p.postprocess(pre.to_vec()).unwrap(), data);
    }

    #[test]
    fn no_prefilter_is_requested() {
        let p = ModelPipeline::new(0);
        assert!(p.prefilter(&[0u8; 8192]).is_none());
    }
}
