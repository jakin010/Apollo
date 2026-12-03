use std::sync::Arc;

use apollo_config::ModelConfig;
use apollo_domain::Classification;
use apollo_inference::PdqHashIndex;

use crate::error::EngineError;

/// A database list as one model run matches against it: the copy taken for
/// the run, and the model's config at the start of the run, so a reload
/// partway doesn't change how the rest of the input is matched.
pub(crate) struct RunList {
    pub(crate) model: Arc<ModelConfig>,
    pub(crate) copy: Arc<PdqHashIndex>,
}

impl RunList {
    /// Match `classifications` from a run of the model against the list, on
    /// the blocking pool.
    pub(crate) async fn match_hashes(
        &self, mut classifications: Vec<Classification>,
    ) -> Result<Vec<Classification>, EngineError> {
        let (model, copy) = (Arc::clone(&self.model), Arc::clone(&self.copy));
        tokio::task::spawn_blocking(move || {
            for c in &mut classifications {
                copy.match_hashes(&model, c)
                    .map_err(|e| EngineError::Inference(e.to_string()))?;
            }
            Ok(classifications)
        })
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?
    }
}
