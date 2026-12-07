use crate::pipeline::{ContentPipeline, LossyParams};
use crate::{Mode, Result};

#[derive(Debug, Clone, Copy, Default)]
pub struct VideoPipeline {
    pub level: u8,
}

impl VideoPipeline {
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
