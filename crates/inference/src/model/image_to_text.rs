use apollo_domain::DecodedImage;
use apollo_domain::cancel::CancelToken;

use crate::InferenceError;

/// A model that reads the text in images (OCR), one image at a time.
pub trait ImageToText: Send + Sync {
    /// The text in each image, one string per input (empty when there is
    /// none). Each image is scaled by the model itself (see [`read_size`](crate::ModelConfigExt::read_size)).
    fn read(&self, images: &[&DecodedImage]) -> Result<Vec<String>, InferenceError>;
    /// [`read`](Self::read), stopped with [`InferenceError::Cancelled`] once
    /// `cancel` fires: checked between images and between an image's bands.
    /// By default only checked before the whole read.
    fn read_cancellable(
        &self, images: &[&DecodedImage], cancel: &CancelToken,
    ) -> Result<Vec<String>, InferenceError> {
        InferenceError::unless_cancelled(cancel)?;
        self.read(images)
    }
    /// A short run that gets the device ready (GPU kernels compiled, buffers
    /// allocated), so the first real image doesn't pay for it.
    fn warm_up(&self) -> Result<(), InferenceError> {
        let blank = DecodedImage {
            width: 1,
            height: 1,
            data: vec![0; 3],
        };
        self.read(&[&blank]).map(drop)
    }
}
