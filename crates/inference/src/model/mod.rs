//! What a loaded model is: the traits a model family implements, the loaded
//! model, and the files it loads from. Also the Hub they are fetched from, and
//! the fingerprints of what a model's results depend on.

pub(crate) mod fingerprint;
mod hub;
mod image_classifier;
mod image_to_text;
mod loaded_model;
mod model_files;
mod text_classifier;

#[cfg(test)]
mod tests;

pub use fingerprint::OUTPUT_VERSION;
pub(crate) use hub::labels_from_config;
pub use hub::{Hub, LabelDownloadError};
pub use image_classifier::ImageClassifier;
pub use image_to_text::ImageToText;
pub use loaded_model::LoadedModel;
pub use model_files::ModelFiles;
pub use text_classifier::TextClassifier;
