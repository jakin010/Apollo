use std::path::Path;

use apollo_domain::task::{Task, TaskState};

use super::Tasks;
use crate::error::EngineError;
use crate::live::Live;

impl Tasks {
    /// Deletes task `task_id`'s data, leaving a tombstone that keeps its id,
    /// owner and request id until retention, and returns the tombstone. The
    /// store removes its results, samples and the result-cache entries made
    /// from its content; its upload is removed when it is staged on this
    /// node. A run of it here stops at once and writes nothing more: no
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
        let deleted = match self.store.delete_task(id).await {
            Ok(Some(deleted)) => deleted,
            Ok(None) => return Err(EngineError::UnknownTask(id.to_string())),
            Err(e) => {
                // It may be a tombstone already, with data left that a repeat
                // removes: its run here stops now all the same.
                if self.is_deleted(id).await {
                    self.stop_run(id);
                }
                return Err(e.into());
            }
        };
        self.stop_run(id);
        for path in &deleted.uploads {
            self.remove_upload(path);
        }
        if deleted.deleted_now {
            tracing::info!(task = %id, cache_entries = deleted.cache_entries, "task deleted");
        }
        self.store
            .get_task(id)
            .await?
            .ok_or_else(|| EngineError::UnknownTask(id.to_string()))
    }

    /// Stops a run of the deleted task `id` here, and gives back its places
    /// in this node's admission.
    fn stop_run(&self, id: &str) {
        self.scheduler.lose_run(id);
        self.scheduler.admission().release(id);
    }

    /// Whether task `id` is a tombstone, or gone. `false` when the database
    /// can't say.
    async fn is_deleted(&self, id: &str) -> bool {
        match self.store.get_task(id).await {
            Ok(Some(task)) => task.state == TaskState::Deleted,
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(task = %id, error = %e, "could not check whether the task was deleted");
                false
            }
        }
    }

    /// Removes `path` when it is staged in this node's upload folder: a
    /// task's input path is read from the database, which other instances
    /// share, so a file anywhere else is left alone.
    fn remove_upload(&self, path: &Path) {
        if !self.uploads.is_staged(path) {
            return;
        }
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(error = %e, "failed to remove a deleted task's upload"),
        }
    }
}
