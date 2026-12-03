use apollo_domain::Classification;

use crate::error::EngineError;

/// What a model gave for one input.
#[derive(Debug)]
pub(super) enum Output {
    Classification(Classification),
    /// The text a model read.
    Text(String),
}

impl Output {
    pub(super) fn into_classification(self) -> Result<Classification, EngineError> {
        match self {
            Output::Classification(c) => Ok(c),
            Output::Text(_) => Err(EngineError::Incompatible(
                "the model reads text; it does not classify".into(),
            )),
        }
    }

    /// Whether a score is NaN or infinite. Only scores: an emitted hash's
    /// `quality` is an integer and its `at` is set later, from the sample's time.
    pub(super) fn has_non_finite(&self) -> bool {
        match self {
            Output::Classification(c) => c.predictions.iter().any(|p| !p.score.is_finite()),
            Output::Text(_) => false,
        }
    }
}
