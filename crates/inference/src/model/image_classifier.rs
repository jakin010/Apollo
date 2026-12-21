use apollo_domain::{Classification, DecodedImage, Label};

use crate::InferenceError;

/// An image classifier: independent per-image classification, batched.
pub trait ImageClassifier: Send + Sync {
    /// Classify a batch of images, one [`Classification`] per input. Label
    /// selection is architecture-specific (vit: top-5 ∪ >0.90; siglip: a sigmoid
    /// threshold).
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError>;
    /// [`classify`](Self::classify) in one forward pass, where each image
    /// whose `keeps_every_score` is true gets every label's score: no
    /// threshold, no `max_results`, no taxonomy child thresholds. The others
    /// get the usual selection. By default the same as `classify`: the model
    /// has no selection to lift.
    fn classify_keeping_every_score(
        &self, images: &[&DecodedImage], _keeps_every_score: &[bool],
    ) -> Result<Vec<Classification>, InferenceError> {
        self.classify(images)
    }
    /// The labels the model can predict (ids as in its predictions).
    fn labels(&self) -> &[Label];
    /// Whether [`labels`](Self::labels) are the model's labels, which a
    /// client looks up by name: false when they come from a repo
    /// `config.json` whose `id2label` repeats a name ([`OutputNames`]).
    ///
    /// [`OutputNames`]: crate::model::OutputNames
    fn labels_known(&self) -> bool {
        true
    }
    /// Side of the square input the model is fed; images of exactly this size
    /// skip resizing (video frames are extracted at this size).
    fn input_size(&self) -> u32;
    /// Whether `classify` only uses an image after resizing it to
    /// `input_size` with [`DecodedImageExt::resized_to_input`](crate::DecodedImageExt::resized_to_input), so a caller may resize ahead of
    /// time, off the model's thread, and get the same result. `false` for a
    /// model that reads the full image (`pdq`).
    fn resizes_to_input(&self) -> bool {
        false
    }
}
