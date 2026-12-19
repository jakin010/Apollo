use std::sync::Arc;

use apollo_domain::slot::Slot;
use apollo_domain::value::Sample;
use apollo_storage::Fence;
use apollo_storage::store::SampleStore;

use crate::error::EngineError;

/// Where a frame scan keeps its classified frames between runs: the scan's
/// slot of its task, each write under the run's fence and the model's
/// current `mr1`.
pub(in crate::runner) struct ScanCheckpoint<'a> {
    store: &'a dyn SampleStore,
    task_id: &'a str,
    slot: Slot,
    mr1: Arc<str>,
    fence: Fence<'a>,
}

impl<'a> ScanCheckpoint<'a> {
    pub(in crate::runner) fn new(
        store: &'a dyn SampleStore, task_id: &'a str, slot: Slot, mr1: Arc<str>, fence: Fence<'a>,
    ) -> Self {
        Self {
            store,
            task_id,
            slot,
            mr1,
            fence,
        }
    }

    /// The frames stored under the current `mr1`, ordered by index. A frame
    /// stored under another `mr1` (or none) was made by another model
    /// revision: it is discarded, and the scan classifies its frame again.
    pub(in crate::runner) async fn load(&self) -> Result<Vec<Sample>, EngineError> {
        let stored = self.store.load_samples(self.task_id, &self.slot).await?;
        let total = stored.len();
        let kept: Vec<Sample> = stored
            .into_iter()
            .filter(|(_, mr1)| mr1.as_deref() == Some(&*self.mr1))
            .map(|(sample, _)| sample)
            .collect();
        if kept.len() < total {
            tracing::debug!(
                task = %self.task_id,
                slot = ?self.slot,
                discarded = total - kept.len(),
                "scan checkpoint under another mr1 discarded"
            );
        }
        Ok(kept)
    }

    /// Stores `frames` under the current `mr1`. A failed write is logged,
    /// not fatal: its frames are only classified again on a resume. A write
    /// the fence refuses means the run lost its claim (or the task is gone):
    /// the scan stops as cancelled, and the run's next write finds the claim
    /// gone.
    pub(in crate::runner) async fn save(&self, frames: &[Sample]) -> Result<(), EngineError> {
        if frames.is_empty() {
            return Ok(());
        }
        match self
            .store
            .append_samples(self.task_id, &self.slot, &self.mr1, frames, self.fence)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(EngineError::Cancelled),
            Err(error) => {
                tracing::warn!(
                    task = %self.task_id,
                    slot = ?self.slot,
                    %error,
                    "scan checkpoint failed"
                );
                Ok(())
            }
        }
    }
}
