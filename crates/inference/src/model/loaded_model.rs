use std::path::Path;

use candle_core::Device;

use apollo_config::{LabelMap, ModelConfig};
use apollo_domain::cancel::CancelToken;
use apollo_domain::{Architecture, DecodedImage, Label};

use super::{ImageClassifier, ImageToText, ModelFiles, TextClassifier};
use crate::InferenceError;
use crate::arch::paddleocr_vl::PaddleOcrVl;
use crate::arch::pdq::PdqClassifier;
use crate::arch::siglip::SiglipClassifier;
use crate::arch::text::TextModel;
use crate::arch::vit::VitClassifier;
use crate::model::ModelSource;

/// A loaded model, by what it takes and gives.
pub enum LoadedModel {
    Image(Box<dyn ImageClassifier>),
    Text(Box<dyn TextClassifier>),
    /// Reads the text in images.
    ImageToText(Box<dyn ImageToText>),
}

impl LoadedModel {
    /// Load the model named by `cfg` onto `device`, with its `files` as read by
    /// [`ModelFiles::read`]: from its `path` folder, else from its `repo`,
    /// downloaded if not cached. `cache_dir` overrides the Hugging Face cache
    /// location when set.
    pub fn load(
        cfg: &ModelConfig, files: &ModelFiles, device: &Device, cache_dir: Option<&Path>,
    ) -> Result<Self, InferenceError> {
        let image = |m: Box<dyn ImageClassifier>| Ok(Self::Image(m));
        match cfg.architecture {
            Architecture::Vit => {
                let configured = Self::configured_labels(cfg, files)?;
                let source = ModelSource::open(cfg, cache_dir)?;
                image(Box::new(VitClassifier::load(
                    &source,
                    cfg,
                    configured.as_ref(),
                    device,
                )?))
            }
            Architecture::Siglip => {
                let source = ModelSource::open(cfg, cache_dir)?;
                image(Box::new(SiglipClassifier::load(
                    &source, cfg, files, device,
                )?))
            }
            // Runs on the CPU, with no weights to fetch.
            Architecture::Pdq => image(Box::new(PdqClassifier::load(cfg, files)?)),
            Architecture::Bert
            | Architecture::Distilbert
            | Architecture::XlmRoberta
            | Architecture::Modernbert
            | Architecture::DebertaV2 => {
                let configured = Self::configured_labels(cfg, files)?;
                let source = ModelSource::open(cfg, cache_dir)?;
                Ok(Self::Text(Box::new(TextModel::load(
                    &source,
                    cfg,
                    configured.as_ref(),
                    device,
                )?)))
            }
            Architecture::PaddleocrVl => {
                let source = ModelSource::open(cfg, cache_dir)?;
                Ok(Self::ImageToText(Box::new(PaddleOcrVl::load(
                    &source, cfg, device,
                )?)))
            }
        }
    }

    /// The labels of a vit or text model the config gives: inline `id2label`,
    /// else its `labels_file`, else its `path` folder's `config.json`, the
    /// last two as read into `files`. `None` for a `repo` model that sets
    /// neither, which takes the repo's `config.json` `id2label`.
    pub(crate) fn configured_labels(
        cfg: &ModelConfig, files: &ModelFiles,
    ) -> Result<Option<LabelMap>, InferenceError> {
        if let Some(inline) = cfg.inline_labels() {
            return inline
                .map(Some)
                .map_err(|e| InferenceError::Config(format!("`id2label` {e}")));
        }
        let (file, shown) = match (&cfg.labels_file, cfg.folder_labels_file()) {
            (Some(path), _) => (path.clone(), format!("`labels_file` '{path}'")),
            (None, Some(file)) => {
                let file = file.display().to_string();
                let shown = format!("the folder's `config.json` '{file}'");
                (file, shown)
            }
            (None, None) => return Ok(None),
        };
        match &files.labels {
            Some(labels) => Ok(Some(labels.clone())),
            None => Err(InferenceError::Config(format!(
                "{shown} could not be read{}",
                files.reason(&file)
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

    /// [`Self::labels`] when they are the model's labels, which a client
    /// looks up by name; `None` for a model whose repo `config.json` repeats
    /// a name in its `id2label`, which runs under those names all the same.
    pub fn known_labels(&self) -> Option<&[Label]> {
        let known = match self {
            LoadedModel::Image(m) => m.labels_known(),
            LoadedModel::Text(m) => m.labels_known(),
            LoadedModel::ImageToText(_) => true,
        };
        known.then(|| self.labels())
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
            LoadedModel::Text(m) => m
                .classify_cancellable(&["warm up"], &CancelToken::new())
                .map(drop),
            LoadedModel::ImageToText(m) => m.warm_up(),
        }
    }
}
