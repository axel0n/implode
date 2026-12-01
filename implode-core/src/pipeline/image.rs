//! Image pipeline — a stub that routes to the generic path.
//!
//! # What v0.1 does
//!
//! `preprocess` returns the input unchanged and `postprocess` is the identity, so an image
//! round-trips through the real LZ + rANS stages exactly as a text file would. That is
//! honest: PNG and JPEG are already entropy coded and are routed as
//! [`crate::ContentType::Archive`] (wrap-and-store), whereas *raw* pixel data genuinely
//! does benefit from a colour transform plus prediction, and that is the work that belongs
//! here.
//!
//! # TODO(vNext): specialised image pipeline
//!
//! 1. **Colour transform.** RGBA <-> YCoCg-R or a reversible BT.709 transform, so that a
//!    smooth gradient stops being an unpredictable 4-tuple and starts being a predictable
//!    set of planes.
//! 2. **Prediction.** MED / LOCO-I predictor per plane, or a Paeth row predictor. This is
//!    where most of the ratio lives for raw images.
//! 3. **Lossy.** [`LossyParams::quality`] drives chroma subsampling and quantisation step
//!    sizes, and [`LossyParams::chroma_subsampling`] the plane layout. Those fields are
//!    already carried in the container, so nothing about the format changes.
//!
//! Until then the trait is implemented as the identity, which is the one transform that is
//! trivially its own inverse — so the routing layer can select this pipeline for
//! [`crate::ContentType::Image`] today and a real implementation lands without any change
//! to the container, the CLI or `routing`.

use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

/// Identity image pipeline. See the module docs.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImagePipeline {
    /// Encoder level within the selected mode, 0..=9. Unused by the identity transform.
    pub level: u8,
}

impl ImagePipeline {
    /// A pipeline at the given level within a mode.
    pub fn new(level: u8) -> Self {
        ImagePipeline {
            level: level.min(9),
        }
    }
}

impl ContentPipeline for ImagePipeline {
    fn name(&self) -> &'static str {
        "image/v0-identity"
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
    fn identity_round_trips() {
        let p = ImagePipeline::new(3);
        let data = b"pretend this is a 4 channel raw frame".to_vec();
        assert_eq!(p.preprocess(&data, Mode::Balanced, None).unwrap(), data);
        assert_eq!(p.postprocess(data.clone()).unwrap(), data);
    }

    #[test]
    fn name_is_stable() {
        assert_eq!(ImagePipeline::new(0).name(), ImagePipeline::new(9).name());
    }
}
