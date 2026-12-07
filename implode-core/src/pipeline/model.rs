use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

#[derive(Debug, Clone, Copy, Default)]
pub struct ModelPipeline {
    pub level: u8,
}

impl ModelPipeline {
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
