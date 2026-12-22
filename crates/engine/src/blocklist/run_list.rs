use std::collections::HashMap;
use std::sync::Arc;

use apollo_config::ModelConfig;
use apollo_domain::Classification;
use apollo_inference::{PDQ_DEFAULT_MAX_DISTANCE, PdqHash, PdqHashIndex};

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
        &self, classifications: Vec<Classification>,
    ) -> Result<Vec<Classification>, EngineError> {
        self.on_blocking_pool(classifications, |model, copy, classifications| {
            for c in classifications {
                copy.match_hashes(model, c)
                    .map_err(|e| EngineError::Inference(e.to_string()))?;
            }
            Ok(())
        })
        .await
    }

    /// Bring stored results of the model, each of one image or one sample, up
    /// to date with the copy, on the blocking pool. One matched against this
    /// very list and version stays as it is, and so does one of low quality,
    /// which was never matched. Never a scan's `aggregated` result: its hashes
    /// leave out near-repeats.
    pub(crate) async fn rematch(
        &self, classifications: Vec<Classification>,
    ) -> Result<Vec<Classification>, EngineError> {
        self.on_blocking_pool(classifications, |model, copy, classifications| {
            let max_distance = model.max_distance.unwrap_or(PDQ_DEFAULT_MAX_DISTANCE);
            // A list may hold millions of entries, and a video repeats frames.
            let mut found = HashMap::new();
            for c in classifications {
                let current = c.list_version == Some(copy.version())
                    && c.list_epoch.as_deref() == Some(copy.epoch());
                if current || c.low_quality {
                    continue;
                }
                let [stored] = c.hashes.as_slice() else {
                    return Err(EngineError::Inference(format!(
                        "a stored result has {} PDQ hashes to match again, not one",
                        c.hashes.len()
                    )));
                };
                // The parse error repeats the hash.
                let hash: PdqHash = stored.hash.parse().map_err(|_| {
                    EngineError::Inference("a stored result's PDQ hash isn't valid".into())
                })?;
                let found = found
                    .entry(hash)
                    .or_insert_with(|| copy.matches(&[hash], max_distance));
                copy.rematch(model, c, found)
                    .map_err(|e| EngineError::Inference(e.to_string()))?;
            }
            Ok(())
        })
        .await
    }

    async fn on_blocking_pool(
        &self, mut classifications: Vec<Classification>,
        work: fn(&ModelConfig, &PdqHashIndex, &mut [Classification]) -> Result<(), EngineError>,
    ) -> Result<Vec<Classification>, EngineError> {
        let (model, copy) = (Arc::clone(&self.model), Arc::clone(&self.copy));
        tokio::task::spawn_blocking(move || {
            work(&model, &copy, &mut classifications)?;
            Ok(classifications)
        })
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?
    }
}
