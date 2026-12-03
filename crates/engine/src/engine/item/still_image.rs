use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use apollo_domain::DecodedImage;
use apollo_inference::DecodedImageExt as _;

use crate::error::EngineError;
use crate::worker::InputShape;

/// A decoded still image, and copies of it resized to the models' input
/// sizes. Each size is resized once, on the blocking pool, and shared by every
/// model of the item that takes it (and by later pipeline steps), so a model's
/// worker thread gets its input ready to batch instead of resizing a
/// full-resolution photo while the GPU waits.
pub(super) struct StillImage {
    /// Shared so each model that needs the full image classifies the same
    /// buffer, uncopied.
    pub(super) full: Arc<DecodedImage>,
    resized: Mutex<HashMap<u32, Arc<tokio::sync::OnceCell<Arc<DecodedImage>>>>>,
}

impl StillImage {
    pub(super) fn new(full: DecodedImage) -> Self {
        Self {
            full: Arc::new(full),
            resized: Mutex::new(HashMap::new()),
        }
    }

    /// The image as a model with `shape` takes it.
    pub(super) async fn input_for(
        &self, shape: InputShape,
    ) -> Result<Arc<DecodedImage>, EngineError> {
        let size = shape.size;
        if !shape.resize_ahead || (self.full.width == size && self.full.height == size) {
            return Ok(Arc::clone(&self.full));
        }
        let cell = Arc::clone(
            self.resized
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(size)
                .or_default(),
        );
        let resized = cell
            .get_or_try_init(|| async {
                let full = Arc::clone(&self.full);
                let img = tokio::task::spawn_blocking(move || full.resized_to_input(size))
                    .await
                    .map_err(|e| EngineError::Join(e.to_string()))?
                    .map_err(|e| EngineError::Inference(e.to_string()))?;
                Ok::<_, EngineError>(Arc::new(img))
            })
            .await?;
        Ok(Arc::clone(resized))
    }
}
