use std::sync::Arc;
use std::time::Duration;

use apollo_config::{ModelConfig, StrategyConfig};
use apollo_domain::cancel::CancelToken;
use apollo_domain::value::{TextOutput, Value};
use apollo_inference::ModelConfigExt;

use crate::error::EngineError;
use crate::runner::scan::{TextScan, Video};
use crate::runner::still_image::StillImage;
use crate::workers::ModelHandle;

/// A step whose model reads the text in an image (OCR), bounded by the
/// model's `timeout` once its weights are loaded.
pub(in crate::runner) struct ReadStep<'a> {
    label: &'a str,
    model: &'a ModelConfig,
    handle: &'a ModelHandle,
    cancel: &'a CancelToken,
}

impl<'a> ReadStep<'a> {
    pub(in crate::runner) fn new(
        label: &'a str, model: &'a ModelConfig, handle: &'a ModelHandle, cancel: &'a CancelToken,
    ) -> Self {
        Self {
            label,
            model,
            handle,
            cancel,
        }
    }

    /// The text of a still. The model sizes the image itself, from the full
    /// one. An image too long and thin for the model fails for good, not as a
    /// read to retry.
    pub(in crate::runner) async fn image(&self, still: &StillImage) -> Result<Value, EngineError> {
        let label = self.label;
        let (width, height) = (still.full.width, still.full.height);
        if self.model.read_size(width, height).is_none() {
            return Err(EngineError::Incompatible(format!(
                "model '{label}' cannot read a {width}x{height} image (its sides are too far apart)"
            )));
        }
        let timeout = Duration::from_secs(u64::from(self.model.timeout));
        let read = self.handle.read_image(Arc::clone(&still.full), self.cancel);
        let text = tokio::time::timeout(timeout, read).await.map_err(|_| {
            EngineError::Timeout(format!("model '{label}' timed out reading an image"))
        })??;
        Ok(Value::Text(TextOutput::still(text)))
    }

    /// The text of a video's frames, planned by `strategy`, as timed parts.
    pub(in crate::runner) async fn video(
        &self, video: &Video, strategy: &StrategyConfig,
    ) -> Result<Value, EngineError> {
        let text = TextScan::new(
            self.label, self.model, strategy, self.handle, video, self.cancel,
        )
        .run()
        .await?;
        Ok(Value::Text(text))
    }
}
