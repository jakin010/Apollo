use apollo_domain::{Classification, DecodedImage, Label};

use crate::InferenceError;

/// An image classifier: independent per-image classification, batched.
pub trait ImageClassifier: Send + Sync {
    /// Classify a batch of images, one [`Classification`] per input. Label
    /// selection is architecture-specific (vit: top-5 ∪ >0.90; siglip: a sigmoid
    /// threshold).
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError>;
    /// The labels the model can predict (ids as in its predictions).
    fn labels(&self) -> &[Label];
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
