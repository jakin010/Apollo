use apollo_domain::task::{Task, TaskState};
use apollo_storage::StorageError;
use apollo_storage::dto::DeletedTask;

use super::Tasks;
use crate::error::EngineError;
use crate::live::Live;

impl Tasks {
    /// Deletes task `task_id`'s data, leaving a tombstone that keeps its id,
    /// owner and request id until retention, and returns the tombstone. The
    /// store removes its results, samples and the result-cache entries made
    /// from its content; its upload is removed when it is staged on this
    /// node (a task's input path is read from the database, which other
    /// instances share, so a file anywhere else is left alone). A run of it here stops at once and writes nothing more: no
    /// cancelled state, no FINISHED event. A run elsewhere stops when its
    /// next renewal finds the claim gone. Idempotent: deleting a deleted task
    /// returns its tombstone again, and repeating a delete that failed
    /// removes what it left.
    pub(crate) async fn delete(&self, live: &Live, task_id: &str) -> Result<Task, EngineError> {
        let tasks = self.clone();
        let id = task_id.to_string();
        Self::spawned(&live.config, async move { tasks.delete_now(&id).await }).await
    }

    async fn delete_now(&self, id: &str) -> Result<Task, EngineError> {
        if self.remove(id).await?.is_none() {
            return Err(EngineError::UnknownTask(id.to_string()));
        }
        self.store
            .get_task(id)
            .await?
            .ok_or_else(|| EngineError::UnknownTask(id.to_string()))
    }

    /// Deletes the task `id` in the store, stops a run of it here and removes
    /// its upload staged here. `None` when there is no such task.
    pub(super) async fn remove(&self, id: &str) -> Result<Option<DeletedTask>, StorageError> {
        let deleted = match self.store.delete_task(id).await {
            Ok(Some(deleted)) => deleted,
            Ok(None) => return Ok(None),
            Err(e) => {
                // It may be a tombstone already, with data left that a repeat
                // removes: its run here stops now all the same.
                if self.is_deleted(id).await {
                    self.stop_run(id);
                }
                return Err(e);
            }
        };
        self.stop_run(id);
        for path in &deleted.uploads {
            self.uploads.remove(id, path);
        }
        if deleted.deleted_now {
            tracing::info!(task = %id, cache_entries = deleted.cache_entries, "task deleted");
        }
        Ok(Some(deleted))
    }

    /// Stops a run of the deleted task `id` here, and gives back its places
    /// in this node's admission.
    pub(super) fn stop_run(&self, id: &str) {
        self.scheduler.lose_run(id);
        self.scheduler.admission().release(id);
    }

    /// Whether task `id` is a tombstone, or gone. `false` when the database
    /// can't say.
    pub(super) async fn is_deleted(&self, id: &str) -> bool {
        match self.store.get_task(id).await {
            Ok(Some(task)) => task.state == TaskState::Deleted,
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(task = %id, error = %e, "could not check whether the task was deleted");
                false
            }
        }
    }
}
