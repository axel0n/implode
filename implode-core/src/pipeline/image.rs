use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

#[derive(Debug, Clone, Copy, Default)]
pub struct ImagePipeline {
    pub level: u8,
}

impl ImagePipeline {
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
