use apollo_domain::DecodedImage;

use crate::error::InferenceError;

/// An image as a model's input.
pub trait DecodedImageExt: Sized {
    /// The image at `size`×`size`, resized as [`Normalization`](crate::Normalization)
    /// resizes it, so a model classifying the result scores it exactly as it
    /// would score the image itself. Lets the engine resize on its blocking
    /// pool instead of on the model's thread.
    ///
    /// Copied as-is when the image already has that size (e.g. video frames
    /// extracted at the model size), else resized from a borrowed view of the
    /// buffer (no copy of the full-resolution image).
    fn resized_to_input(&self, size: u32) -> Result<Self, InferenceError>;
}

impl DecodedImageExt for DecodedImage {
    fn resized_to_input(&self, size: u32) -> Result<Self, InferenceError> {
        if self.width == size && self.height == size {
            if self.data.len() != self.pixel_count() * 3 {
                return Err(InferenceError::Preprocess(
                    "image buffer length does not match dimensions".into(),
                ));
            }
            return Ok(self.clone());
        }
        let view = image::ImageBuffer::<image::Rgb<u8>, &[u8]>::from_raw(
            self.width,
            self.height,
            self.data.as_slice(),
        )
        .ok_or_else(|| {
            InferenceError::Preprocess("image buffer length does not match dimensions".into())
        })?;
        let resized =
            image::imageops::resize(&view, size, size, image::imageops::FilterType::Triangle);
        Ok(DecodedImage {
            width: size,
            height: size,
            data: resized.into_raw(),
        })
    }
}
