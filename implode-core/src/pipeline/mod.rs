pub mod audio;
pub mod generic;
pub mod image;
pub mod model;
pub mod video;

use crate::filters::Filter;
use crate::Mode;
use std::borrow::Cow;

pub use audio::AudioPipeline;
pub use generic::GenericTextBinaryPipeline;
pub use image::ImagePipeline;
pub use model::ModelPipeline;
pub use video::VideoPipeline;

pub type LossyParams = crate::LossyParams;

pub trait ContentPipeline: Send + Sync {
    fn name(&self) -> &'static str;

    fn preprocess<'a>(
        &self,
        data: &'a [u8],
        mode: Mode,
        lossy: Option<LossyParams>,
    ) -> crate::Result<Cow<'a, [u8]>>;

    fn postprocess(&self, data: Vec<u8>) -> crate::Result<Vec<u8>>;

    fn prefilter(&self, _data: &[u8]) -> Filter {
        Filter::None
    }

    fn prefilter_candidates(&self, data: &[u8]) -> Vec<Filter> {
        vec![self.prefilter(data)]
    }
}
