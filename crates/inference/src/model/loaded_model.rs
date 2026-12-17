use std::path::Path;

use candle_core::Device;

use apollo_config::{LabelMap, ModelConfig};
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
                let configured = Self::configured_labels(cfg, files)?;
                let hub = Hub::open(cfg, cache_dir)?;
                image(Box::new(VitClassifier::load(
                    &hub,
                    cfg,
                    configured.as_ref(),
                    device,
                )?))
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
                let configured = Self::configured_labels(cfg, files)?;
                let hub = Hub::open(cfg, cache_dir)?;
                Ok(Self::Text(Box::new(TextModel::load(
                    &hub,
                    cfg,
                    configured.as_ref(),
                    device,
                )?)))
            }
            Architecture::PaddleocrVl => {
                let hub = Hub::open(cfg, cache_dir)?;
                Ok(Self::ImageToText(Box::new(PaddleOcrVl::load(
                    &hub, cfg, device,
                )?)))
            }
        }
    }

    /// The labels of a vit or text model `cfg` sets itself: inline `id2label`,
    /// else its `labels_file` as read into `files`. `None` when it sets neither,
    /// and the model takes the repo's `config.json` `id2label`.
    pub(crate) fn configured_labels(
        cfg: &ModelConfig, files: &ModelFiles,
    ) -> Result<Option<LabelMap>, InferenceError> {
        if let Some(inline) = cfg.inline_labels() {
            return inline
                .map(Some)
                .map_err(|e| InferenceError::Config(format!("`id2label` {e}")));
        }
        let Some(path) = cfg.labels_file.as_deref() else {
            return Ok(None);
        };
        match &files.labels {
            Some(labels) => Ok(Some(labels.clone())),
            None => Err(InferenceError::Config(format!(
                "`labels_file` '{path}' could not be read{}",
                files.reason(path)
            ))),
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
