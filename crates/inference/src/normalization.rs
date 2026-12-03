//! Pixel → tensor preparation: resize, scale to [0,1], per-channel normalize.

use candle_core::{DType, Device, Tensor};

use apollo_domain::DecodedImage;

use crate::error::InferenceError;
use crate::hub::Hub;

/// How a model wants its pixels: square resize target plus per-channel mean/std.
#[derive(Debug, Clone)]
pub struct Normalization {
    pub size: usize,
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

impl Normalization {
    /// The centered default many ViT checkpoints use: mean/std of 0.5 → [-1, 1].
    pub fn centered(size: usize) -> Self {
        Self {
            size,
            mean: [0.5; 3],
            std: [0.5; 3],
        }
    }

    /// Build a [`Normalization`] for a repo: read `preprocessor_config.json`
    /// (`image_mean` / `image_std` / `size`, each defaulting when absent), or the
    /// centered default at `fallback_size` (the model's `image_size`) when the repo
    /// has no such file. A failed fetch or an unreadable file is an error.
    pub(crate) fn from_hub(hub: &Hub, fallback_size: usize) -> Result<Self, InferenceError> {
        const NAME: &str = "preprocessor_config.json";
        let Some(path) = hub.optional_file(NAME)? else {
            return Ok(Self::centered(fallback_size));
        };
        let bytes = std::fs::read(&path)
            .map_err(|e| InferenceError::Config(format!("{NAME} could not be read: {e}")))?;
        let v: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| InferenceError::Config(format!("{NAME} is not valid JSON: {e}")))?;
        Ok(Self {
            size: read_size(&v).unwrap_or(fallback_size),
            mean: read_triple(&v, "image_mean").unwrap_or([0.5; 3]),
            std: read_triple(&v, "image_std").unwrap_or([0.5; 3]),
        })
    }

    /// Resize each image to `size`×`size`, convert to CHW f32 in [0,1], normalize, and
    /// stack into a batch tensor `(B, 3, size, size)`.
    pub(crate) fn preprocess(
        &self, images: &[&DecodedImage], device: &Device,
    ) -> Result<Tensor, InferenceError> {
        let mean = Tensor::from_vec(self.mean.to_vec(), (3, 1, 1), device)?;
        let std = Tensor::from_vec(self.std.to_vec(), (3, 1, 1), device)?;

        let mut tensors = Vec::with_capacity(images.len());
        for img in images {
            let resized = resize_rgb(img, self.size as u32)?;
            let t = Tensor::from_vec(resized, (self.size, self.size, 3), device)?
                .to_dtype(DType::F32)?
                .permute((2, 0, 1))? // HWC -> CHW
                .affine(1.0 / 255.0, 0.0)?; // scale to [0, 1]
            let t = t.broadcast_sub(&mean)?.broadcast_div(&std)?;
            tensors.push(t);
        }
        Ok(Tensor::stack(&tensors, 0)?)
    }
}

/// `img` at `size`×`size`, resized as [`Normalization::preprocess`] resizes it, so a model
/// classifying the result scores it exactly as it would score `img`. Lets the
/// engine resize on its blocking pool instead of on the model's thread.
pub fn resize_to_input(img: &DecodedImage, size: u32) -> Result<DecodedImage, InferenceError> {
    Ok(DecodedImage {
        width: size,
        height: size,
        data: resize_rgb(img, size)?,
    })
}

/// The pixels at `size`×`size`: copied as-is when the image already has that
/// size (e.g. video frames extracted at the model size), else resized from a
/// borrowed view of the buffer (no copy of the full-resolution image).
fn resize_rgb(img: &DecodedImage, size: u32) -> Result<Vec<u8>, InferenceError> {
    if img.width == size && img.height == size {
        if img.data.len() != img.pixel_count() * 3 {
            return Err(InferenceError::Preprocess(
                "image buffer length does not match dimensions".into(),
            ));
        }
        return Ok(img.data.clone());
    }
    let view = image::ImageBuffer::<image::Rgb<u8>, &[u8]>::from_raw(
        img.width,
        img.height,
        img.data.as_slice(),
    )
    .ok_or_else(|| {
        InferenceError::Preprocess("image buffer length does not match dimensions".into())
    })?;
    let resized = image::imageops::resize(&view, size, size, image::imageops::FilterType::Triangle);
    Ok(resized.into_raw())
}

fn read_triple(v: &serde_json::Value, key: &str) -> Option<[f32; 3]> {
    let arr = v.get(key)?.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    let mut out = [0f32; 3];
    for (i, x) in arr.iter().enumerate() {
        out[i] = x.as_f64()? as f32;
    }
    Some(out)
}

fn read_size(v: &serde_json::Value) -> Option<usize> {
    let size = v.get("size")?;
    if let Some(n) = size.as_u64() {
        return Some(n as usize);
    }
    if let Some(h) = size.get("height").and_then(serde_json::Value::as_u64) {
        return Some(h as usize);
    }
    if let Some(s) = size
        .get("shortest_edge")
        .and_then(serde_json::Value::as_u64)
    {
        return Some(s as usize);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHub;

    const PREPROCESSOR: &str = "preprocessor_config.json";

    #[test]
    fn a_repo_without_a_preprocessor_config_gets_the_centered_default() {
        let fake = FakeHub::new(&[], &[]);
        let norm = Normalization::from_hub(fake.hub(), 224).unwrap();
        assert_eq!((norm.size, norm.mean, norm.std), (224, [0.5; 3], [0.5; 3]));
    }

    #[test]
    fn a_repo_without_a_preprocessor_config_keeps_the_default_when_the_hub_is_down() {
        let fake = FakeHub::new(&[], &[]);
        Normalization::from_hub(fake.hub(), 224).unwrap();
        fake.answer(PREPROCESSOR, 500);
        let norm = Normalization::from_hub(fake.hub(), 224).unwrap();
        assert_eq!((norm.size, norm.mean, norm.std), (224, [0.5; 3], [0.5; 3]));
    }

    #[test]
    fn a_preprocessor_config_sets_size_mean_and_std() {
        let json = br#"{"size": {"height": 384, "width": 384},
            "image_mean": [0.485, 0.456, 0.406], "image_std": [0.229, 0.224, 0.225]}"#;
        let fake = FakeHub::new(&[(PREPROCESSOR, json)], &[]);
        let norm = Normalization::from_hub(fake.hub(), 224).unwrap();
        assert_eq!(norm.size, 384);
        assert_eq!(norm.mean, [0.485, 0.456, 0.406]);
        assert_eq!(norm.std, [0.229, 0.224, 0.225]);
    }

    #[test]
    fn keys_a_preprocessor_config_lacks_keep_their_defaults() {
        let fake = FakeHub::new(&[(PREPROCESSOR, br#"{"size": 256}"#)], &[]);
        let norm = Normalization::from_hub(fake.hub(), 224).unwrap();
        assert_eq!((norm.size, norm.mean, norm.std), (256, [0.5; 3], [0.5; 3]));
    }

    #[test]
    fn a_preprocessor_config_that_is_not_json_is_an_error() {
        let fake = FakeHub::new(&[(PREPROCESSOR, b"{ not json")], &[]);
        let err = Normalization::from_hub(fake.hub(), 224)
            .unwrap_err()
            .to_string();
        assert!(err.contains(PREPROCESSOR), "{err}");
    }

    #[test]
    fn a_failed_preprocessor_config_fetch_is_an_error_not_the_default() {
        let fake = FakeHub::new(&[], &[(PREPROCESSOR, 500)]);
        let err = Normalization::from_hub(fake.hub(), 224)
            .unwrap_err()
            .to_string();
        assert!(err.contains(PREPROCESSOR), "{err}");
    }

    #[test]
    fn preprocess_produces_batched_chw() {
        let img = DecodedImage {
            width: 2,
            height: 2,
            data: vec![0u8; 2 * 2 * 3],
        };
        let norm = Normalization::centered(4);
        let batch = norm.preprocess(&[&img, &img], &Device::Cpu).unwrap();
        assert_eq!(batch.dims(), &[2, 3, 4, 4]);
    }

    #[test]
    fn resizing_ahead_gives_the_same_tensor() {
        let (width, height) = (61, 37);
        let data = (0..width * height * 3)
            .map(|i| (i * 7 % 251) as u8)
            .collect::<Vec<_>>();
        let img = DecodedImage {
            width,
            height,
            data,
        };
        let norm = Normalization::centered(16);
        let resized = resize_to_input(&img, 16).unwrap();
        assert_eq!((resized.width, resized.height), (16, 16));
        let direct = norm.preprocess(&[&img], &Device::Cpu).unwrap();
        let ahead = norm.preprocess(&[&resized], &Device::Cpu).unwrap();
        assert_eq!(
            direct.flatten_all().unwrap().to_vec1::<f32>().unwrap(),
            ahead.flatten_all().unwrap().to_vec1::<f32>().unwrap()
        );
    }
}
