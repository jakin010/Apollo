use apollo_domain::{DecodedImage, Label};

use super::{ImageClassifier, ImageToText, TextClassifier};
use crate::InferenceError;

/// A loaded model, by what it takes and gives.
pub enum LoadedModel {
    Image(Box<dyn ImageClassifier>),
    Text(Box<dyn TextClassifier>),
    /// Reads the text in images.
    ImageToText(Box<dyn ImageToText>),
}

impl LoadedModel {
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
