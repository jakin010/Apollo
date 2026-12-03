use apollo_domain::{Classification, Label};

use crate::InferenceError;

/// A text classifier: independent per-text classification, batched.
pub trait TextClassifier: Send + Sync {
    /// Classify a batch of texts, one [`Classification`] per input: the top 5
    /// labels plus any above 0.90.
    fn classify(&self, texts: &[&str]) -> Result<Vec<Classification>, InferenceError>;
    /// The labels the model can predict (ids as in its predictions).
    fn labels(&self) -> &[Label];
}
