//! Video pipeline — a stub that routes to the generic path.
//!
//! # What v0.1 does
//!
//! `preprocess` returns the input unchanged and `postprocess` is the identity, so raw
//! frame data round-trips through the real LZ + rANS stages exactly as a text file would.
//! Container formats (mp4, mkv, webm) are routed as [`crate::ContentType::Archive`]
//! (wrap-and-store) because they are already entropy coded.
//!
//! # TODO(vNext): specialised video pipeline
//!
//! 1. **Frame indexing.** A lightweight keyframe/structure walk so the engine can treat
//!    GOPs as chunks and keep only the frames a user asked for. The chunk table already
//!    supports random access; this is what would make it frame-granular.
//! 2. **Colour transform + prediction per plane**, exactly as in [`super::image`], but
//!    applied per frame with the chroma planes at a different resolution.
//! 3. **Motion estimation.** A small block-matching search feeding residual frames. This
//!    is the difference between "compressed" and "encoded", and it is the reason a video
//!    pipeline cannot be a thin wrapper over the image one.
//! 4. **Lossy.** [`LossyParams::chroma_subsampling`] and [`LossyParams::quality`], both
//!    already carried in the container.
//!
//! The transform is the identity here, which is trivially its own inverse, so selecting
//! this pipeline for [`crate::ContentType::Video`] today costs nothing and a real
//! implementation lands without changing the container, the CLI or `routing`.

use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

/// Identity video pipeline. See the module docs.
#[derive(Debug, Clone, Copy, Default)]
pub struct VideoPipeline {
    /// Encoder level within the selected mode, 0..=9. Unused by the identity transform.
    pub level: u8,
}

impl VideoPipeline {
    /// A pipeline at the given level within a mode.
    pub fn new(level: u8) -> Self {
        VideoPipeline {
            level: level.min(9),
        }
    }
}

impl ContentPipeline for VideoPipeline {
    fn name(&self) -> &'static str {
        "video/v0-identity"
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
        let p = VideoPipeline::new(1);
        let data = b"pretend this is a planar yuv420 frame".to_vec();
        assert_eq!(p.preprocess(&data, Mode::Neutron, None).unwrap(), data);
        assert_eq!(p.postprocess(data.clone()).unwrap(), data);
    }

    #[test]
    fn no_prefilter_is_requested() {
        let p = VideoPipeline::new(1);
        assert!(p.prefilter(&[7u8; 4096]).is_none());
    }
}
