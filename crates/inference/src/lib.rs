//! `apollo-inference` — load Hugging Face image and text classifiers, and
//! models that read the text in images, with candle and run them on the best
//! available device.
//!
//! [`select_device`] picks CUDA → Metal → CPU (Metal is compiled in automatically
//! on macOS; CUDA is opt-in via the `cuda` feature). [`LoadedModel::load`]
//! downloads a model from the Hub (cached) and loads an [`ImageClassifier`]
//! (images, and video frame by frame), a [`TextClassifier`], or an
//! [`ImageToText`] model (OCR). The `arch` module is the seam where model
//! families plug in.
//!
//! Loading and inference are synchronous (candle + safetensors mmap + Hub I/O);
//! the async engine runs them on blocking threads.

mod arch;
mod device;
mod error;
mod ext;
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
pub use ext::{ModelConfigExt, PipelineConfigExt};
pub use fingerprint::OUTPUT_VERSION;
pub use model::{ImageClassifier, ImageToText, LoadedModel, ModelFiles, TextClassifier};
pub use normalization::{Normalization, resize_to_input};
