use std::path::Path;

use candle_core::Device;

use apollo_config::ModelConfig;
use apollo_domain::{Architecture, DecodedImage, Label};

use super::{ImageClassifier, ImageToText, ModelFiles, TextClassifier};
use crate::InferenceError;
use crate::arch::paddleocr_vl::PaddleOcrVl;
use crate::arch::pdq::PdqClassifier;
use crate::arch::siglip::SiglipClassifier;
use crate::arch::text::TextModel;
use crate::arch::vit::VitClassifier;
use crate::model::Hub;

/// A loaded model, by what it takes and gives.
pub enum LoadedModel {
    Image(Box<dyn ImageClassifier>),
    Text(Box<dyn TextClassifier>),
    /// Reads the text in images.
    ImageToText(Box<dyn ImageToText>),
}

impl LoadedModel {
    /// Download (if not cached) and load the model named by `cfg` onto `device`,
    /// with its `files` as read by [`ModelFiles::read`]. `cache_dir` overrides the
    /// Hugging Face cache location when set.
    pub fn load(
        cfg: &ModelConfig, files: &ModelFiles, device: &Device, cache_dir: Option<&Path>,
    ) -> Result<Self, InferenceError> {
        let image = |m: Box<dyn ImageClassifier>| Ok(Self::Image(m));
        match cfg.architecture {
            Architecture::Vit => {
                let hub = Hub::open(cfg, cache_dir)?;
                image(Box::new(VitClassifier::load(&hub, device)?))
            }
            Architecture::Siglip => {
                let hub = Hub::open(cfg, cache_dir)?;
                image(Box::new(SiglipClassifier::load(&hub, cfg, files, device)?))
            }
            // Runs on the CPU, with no weights to fetch.
            Architecture::Pdq => image(Box::new(PdqClassifier::load(cfg, files)?)),
            Architecture::Bert
            | Architecture::Distilbert
            | Architecture::XlmRoberta
            | Architecture::Modernbert
            | Architecture::DebertaV2 => {
                let hub = Hub::open(cfg, cache_dir)?;
                Ok(Self::Text(Box::new(TextModel::load(&hub, cfg, device)?)))
            }
            Architecture::PaddleocrVl => {
                let hub = Hub::open(cfg, cache_dir)?;
                Ok(Self::ImageToText(Box::new(PaddleOcrVl::load(
                    &hub, cfg, device,
                )?)))
            }
        }
    }

    /// The labels it predicts; none for a model that reads text.
    pub fn labels(&self) -> &[Label] {
        match self {
            LoadedModel::Image(m) => m.labels(),
            LoadedModel::Text(m) => m.labels(),
            LoadedModel::ImageToText(_) => &[],
        }
    }

    /// Run a tiny input through the model: the first run compiles GPU kernels
    /// and allocates buffers, and can take seconds that would otherwise come
    /// out of the first real request's timeout.
    pub fn warm_up(&self) -> Result<(), InferenceError> {
        match self {
            LoadedModel::Image(m) => {
                let warm = DecodedImage {
                    width: 1,
                    height: 1,
                    data: vec![0; 3],
                };
                m.classify(&[&warm]).map(drop)
            }
            LoadedModel::Text(m) => m.classify(&["warm up"]).map(drop),
            LoadedModel::ImageToText(m) => m.warm_up(),
        }
    }
}
