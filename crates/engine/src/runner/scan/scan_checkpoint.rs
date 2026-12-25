use std::sync::Arc;

use apollo_domain::slot::Slot;
use apollo_domain::value::Sample;

use crate::error::EngineError;
use crate::runner::run_store::{RunStore, Written};

/// Where a frame scan keeps its classified frames between runs: the scan's
/// slot in the run's store, each write under the model's current `mr1`.
pub(in crate::runner) struct ScanCheckpoint<'a> {
    store: &'a dyn RunStore,
    slot: Slot,
    mr1: Arc<str>,
}

impl<'a> ScanCheckpoint<'a> {
    pub(in crate::runner) fn new(store: &'a dyn RunStore, slot: Slot, mr1: Arc<str>) -> Self {
        Self { store, slot, mr1 }
    }

    /// The frames stored under the current `mr1`, ordered by index. A frame
    /// stored under another `mr1` (or none) was made by another model
    /// revision: it is discarded, and the scan classifies its frame again.
    pub(in crate::runner) async fn load(&self) -> Result<Vec<Sample>, EngineError> {
        let stored = self.store.samples(&self.slot).await?;
        let total = stored.len();
        let kept: Vec<Sample> = stored
            .into_iter()
            .filter(|(_, mr1)| mr1.as_deref() == Some(&*self.mr1))
            .map(|(sample, _)| sample)
            .collect();
        if kept.len() < total {
            tracing::debug!(
                task = %self.store.label(),
                slot = ?self.slot,
                discarded = total - kept.len(),
                "scan checkpoint under another mr1 discarded"
            );
        }
        Ok(kept)
    }

    /// Stores `frames` under the current `mr1`. A failed write is logged,
    /// not fatal: its frames are only classified again on a resume. One that
    /// finds the claim (or the task) gone writes nothing: the scan stops as
    /// cancelled, and the run's next write finds the claim gone.
    pub(in crate::runner) async fn save(&self, frames: &[Sample]) -> Result<(), EngineError> {
        if frames.is_empty() {
            return Ok(());
        }
        let written = self.store.append_samples(&self.slot, &self.mr1, frames);
        match written.await {
            Ok(Written::Stored) => Ok(()),
            Ok(Written::Gone) => Err(EngineError::Cancelled),
            Err(error) => {
                // The line names the store's own error, without the engine's
                // "storage error" before it.
                let error: &dyn std::fmt::Display = match &error {
                    EngineError::Storage(error) => error,
                    error => error,
                };
                tracing::warn!(
                    task = %self.store.label(),
                    slot = ?self.slot,
                    %error,
                    "scan checkpoint failed"
                );
                Ok(())
            }
        }
    }
}
