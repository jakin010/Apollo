//! What a loaded model is: the traits a model family implements, the loaded
//! model, and the files it loads from.

mod image_classifier;
mod image_to_text;
mod loaded_model;
mod model_files;
mod text_classifier;

pub use image_classifier::ImageClassifier;
pub use image_to_text::ImageToText;
pub use loaded_model::LoadedModel;
pub use model_files::ModelFiles;
pub use text_classifier::TextClassifier;
