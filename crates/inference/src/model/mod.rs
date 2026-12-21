//! What a loaded model is: the traits a model family implements, the loaded
//! model, the files it loads from, their content hashes and the source they
//! come from. Also the Hub they are fetched from, and the fingerprints of
//! what a model's results depend on.

mod file_hash_cache;
pub(crate) mod fingerprint;
mod hub;
mod image_classifier;
mod image_to_text;
mod loaded_model;
mod model_files;
mod model_source;
mod output_names;
mod text_classifier;

#[cfg(test)]
mod tests;

pub use file_hash_cache::FileHashCache;
pub use fingerprint::OUTPUT_VERSION;
pub(crate) use hub::labels_from_config;
pub use hub::{Hub, LabelDownloadError};
pub use image_classifier::ImageClassifier;
pub use image_to_text::ImageToText;
pub use loaded_model::LoadedModel;
pub use model_files::{FileStamp, ModelFiles};
pub(crate) use model_source::ModelSource;
pub(crate) use output_names::OutputNames;
pub use text_classifier::TextClassifier;
