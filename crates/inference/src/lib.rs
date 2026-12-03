//! `apollo-inference` — load Hugging Face image and text classifiers, and
//! models that read the text in images, with candle and run them on the best
//! available device.
//!
//! [`select_device`] picks CUDA → Metal → CPU (Metal is compiled in automatically
//! on macOS; CUDA is opt-in via the `cuda` feature). [`load`] downloads a model
//! from the Hub (cached) and returns a [`LoadedModel`]: an [`ImageClassifier`]
//! (images, and video frame by frame), a [`TextClassifier`], or an
//! [`ImageToText`] model (OCR). The `arch` module is the seam where model
//! families plug in.
//!
//! Loading and inference are synchronous (candle + safetensors mmap + Hub I/O);
//! the async engine runs them on blocking threads.

use std::path::Path;

use candle_core::Device;

use apollo_config::ModelConfig;
use apollo_domain::{Architecture, Label};

use crate::arch::paddleocr_vl::PaddleOcrVl;

mod arch;
mod device;
mod error;
mod fingerprint;
mod hub;
mod model;
mod normalization;
#[cfg(test)]
mod testing;

pub use arch::pdq::{
    DEFAULT_MAX_DISTANCE as PDQ_DEFAULT_MAX_DISTANCE,
    DEFAULT_MIN_QUALITY as PDQ_DEFAULT_MIN_QUALITY, EntryMatch as PdqEntryMatch,
    HashIndex as PdqHashIndex, ListEntry as PdqListEntry, PdqHash,
};
pub use device::{DeviceKind, open_device, select_device};
pub use error::InferenceError;
pub use fingerprint::{OUTPUT_VERSION, config_revision, output_fingerprint, pipeline_revision};
pub use model::{ImageClassifier, ImageToText, LoadedModel, ModelFiles, TextClassifier};
pub use normalization::{Normalization, resize_to_input};

/// The size a model that reads text (`paddleocr_vl`) reads an image of
/// `width`×`height` at: its shape kept, scaled to the model's pixel range
/// (capped by the config's `max_pixels`), each side on its patch grid. Video
/// frames are extracted at this size. `None` for other architectures (they
/// take a fixed square, see [`ImageClassifier::input_size`]), or when the
/// image is too long and thin for the model.
pub fn read_size(cfg: &ModelConfig, width: u32, height: u32) -> Option<(u32, u32)> {
    match cfg.architecture {
        Architecture::PaddleocrVl => PaddleOcrVl::fit(width, height, PaddleOcrVl::max_pixels(cfg)),
        _ => None,
    }
}

/// The labels of the model `cfg` names, read without loading or downloading
/// anything: from the config (siglip `labels` or `taxonomy_file`) or the
/// repo's cached `config.json` (vit). `None` when they cannot be read that way
/// (e.g. a vit model that was never downloaded).
pub fn labels(cfg: &ModelConfig, cache_dir: Option<&Path>) -> Option<Vec<Label>> {
    match cfg.architecture {
        Architecture::Siglip => match cfg.taxonomy_file.as_deref() {
            Some(path) => {
                let tax = apollo_config::Taxonomy::load(Path::new(path)).ok()?;
                Some(
                    tax.children
                        .into_iter()
                        .map(|c| Label {
                            id: c.id,
                            name: c.name,
                        })
                        .collect(),
                )
            }
            None => Some(Label::indexed(&cfg.labels)),
        },
        Architecture::Pdq => arch::pdq::category_labels(cfg).ok(),
        // Reads text; no labels.
        Architecture::PaddleocrVl => Some(Vec::new()),
        Architecture::Vit
        | Architecture::Bert
        | Architecture::Distilbert
        | Architecture::XlmRoberta
        | Architecture::Modernbert
        | Architecture::DebertaV2 => {
            let path = hub::Hub::cached_file(cfg, cache_dir, "config.json")?;
            let bytes = std::fs::read(path).ok()?;
            let names = hub::labels_from_config(&bytes).ok()?;
            Some(Label::indexed(&names))
        }
    }
}

/// Download (if not cached) and load the model named by `cfg` onto `device`,
/// with its `files` as read by [`ModelFiles::read`]. `cache_dir` overrides the
/// Hugging Face cache location when set.
pub fn load(
    cfg: &ModelConfig, files: &ModelFiles, device: &Device, cache_dir: Option<&Path>,
) -> Result<LoadedModel, InferenceError> {
    let image = |m: Box<dyn ImageClassifier>| Ok(LoadedModel::Image(m));
    match cfg.architecture {
        Architecture::Vit => {
            let hub = hub::Hub::open(cfg, cache_dir)?;
            image(Box::new(arch::vit::load(&hub, device)?))
        }
        Architecture::Siglip => {
            let hub = hub::Hub::open(cfg, cache_dir)?;
            image(Box::new(arch::siglip::SiglipClassifier::load(
                &hub, cfg, files, device,
            )?))
        }
        // Runs on the CPU, with no weights to fetch.
        Architecture::Pdq => image(Box::new(arch::pdq::PdqClassifier::load(cfg, files)?)),
        Architecture::Bert
        | Architecture::Distilbert
        | Architecture::XlmRoberta
        | Architecture::Modernbert
        | Architecture::DebertaV2 => {
            let hub = hub::Hub::open(cfg, cache_dir)?;
            Ok(LoadedModel::Text(Box::new(arch::text::TextModel::load(
                &hub, cfg, device,
            )?)))
        }
        Architecture::PaddleocrVl => {
            let hub = hub::Hub::open(cfg, cache_dir)?;
            Ok(LoadedModel::ImageToText(Box::new(PaddleOcrVl::load(
                &hub, cfg, device,
            )?)))
        }
    }
}
