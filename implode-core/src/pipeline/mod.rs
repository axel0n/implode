//! Content pipelines.
//!
//! Every content class the routing layer knows about gets a [`ContentPipeline`]. Only
//! [`generic::GenericTextBinaryPipeline`] is real in v0.1; [`image`], [`audio`],
//! [`video`] and [`model`] are honest stubs that fall back to the generic path so the
//! engine still round-trips an image today, and can be filled in without touching the
//! container, the CLI or the routing layer.
//!
//! `already_compressed` is a fifth option rather than a pipeline: it is a *routing
//! decision* (do not spend time) that still wraps the payload in a `.vdx`.

pub mod audio;
pub mod generic;
pub mod image;
pub mod model;
pub mod video;

use crate::filters::Filter;
use crate::Mode;

pub use audio::AudioPipeline;
pub use generic::GenericTextBinaryPipeline;
pub use image::ImagePipeline;
pub use model::ModelPipeline;
pub use video::VideoPipeline;

/// Parameters for a lossy transform. See [`crate::LossyParams`].
pub type LossyParams = crate::LossyParams;

/// The interface every content-specific transform implements.
///
/// The trait is deliberately coarse: `preprocess` runs on the way in, `postprocess` on
/// the way out, and both are expected to be inverses. Everything else (matching,
/// entropy coding, chunking, the container) is shared, so a pipeline only ever deals
/// with "make this data cheaper for the shared LZ + rANS stages".
///
/// `Send + Sync` because pipeline values are shared across rayon workers: the chunk
/// planner picks one pipeline per file and every chunk worker asks it for its prefilter.
/// Every implementation is a small `Copy` config value, so the bound costs nothing — but
/// stating it here means a future stateful pipeline has to say how it is shared.
pub trait ContentPipeline: Send + Sync {
    /// Stable name written into the container's `PIPELINE` TLV.
    fn name(&self) -> &'static str;

    /// Transform the data before the shared LZ + rANS stages.
    ///
    /// `lossy` is `None` for a lossless request. A pipeline that cannot honour a lossy
    /// request must return an error rather than silently produce lossless output, or
    /// fall back deliberately — see the stubs for the pattern.
    fn preprocess(&self, data: &[u8], mode: Mode, lossy: Option<LossyParams>) -> crate::Result<Vec<u8>>;

    /// Exactly inverse of [`ContentPipeline::preprocess`].
    fn postprocess(&self, data: &[u8]) -> crate::Result<Vec<u8>>;

    /// A cheap pre-LZ filter this content class wants, decided from the bytes alone.
    ///
    /// This exists as a separate hook rather than being folded into `preprocess` because
    /// of *where the parameters live*. A `preprocess` transform is recovered by running
    /// `postprocess`, which only sees the decoded bytes. A filter's parameters (today just
    /// a delta distance) are instead written into the front of the chunk payload, so the
    /// decoder undoes it from the descriptor rather than by re-deriving it — which is
    /// what makes it safe for the choice to depend on the data.
    ///
    /// The decision **must** be reproducible from `data` alone; a decoder never runs it.
    /// Returning [`Filter::None`] (the default) is always safe.
    fn prefilter(&self, _data: &[u8]) -> Filter {
        Filter::None
    }
}
