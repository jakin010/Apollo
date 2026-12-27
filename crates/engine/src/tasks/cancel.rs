use apollo_storage::dto::CancelAsked;

use super::Tasks;
use crate::error::EngineError;
use crate::live::Live;

/// How often a cancel tries to end a task that waits. Past it the task has
/// moved in and out of the line each time, and the clean-up ends it.
pub(super) const TRIES: u32 = 3;

impl Tasks {
    /// Requests the cancel of task `task_id`. Idempotent: a no-op returning
    /// `Ok` when the task has finished (or was deleted).
    ///
    /// The cancel is stored first, in a write that touches only an
    /// unfinished task, so a task that finished meanwhile stays finished.
    /// A task that waits is then finished `Cancelled` before this returns.
    /// Of a held one a run here is stopped, at once while it waits for a
    /// model's load and else at its next check (between frames, bands
    /// and windows), and finishes the task `Cancelled`. Its places in this
    /// node's admission are given back. A run elsewhere learns of the
    /// cancel at its next lease renewal. This never waits for a run.
    pub(crate) async fn cancel(&self, live: &Live, task_id: &str) -> Result<(), EngineError> {
        let tasks = self.clone();
        let id = task_id.to_string();
        Self::spawned(&live.config, async move { tasks.cancel_now(&id).await }).await
    }

    async fn cancel_now(&self, id: &str) -> Result<(), EngineError> {
        let task = self
            .store
            .get_task(id)
            .await?
            .ok_or_else(|| EngineError::UnknownTask(id.to_string()))?;
        if task.state.is_terminal() {
            return Ok(());
        }
        for _ in 0..TRIES {
            match self.store.request_cancel(id).await? {
                CancelAsked::Over => return Ok(()),
                CancelAsked::Held => {
                    self.scheduler.cancel_run(id);
                    self.scheduler.admission().release(id);
                    tracing::info!(task = %id, "task cancellation requested");
                    return Ok(());
                }
                CancelAsked::Waits(waiting) => {
                    if self.scheduler.end_cancelled(&task, &waiting).await? {
                        return Ok(());
                    }
                }
            }
        }
        tracing::info!(task = %id, "task cancellation requested; the clean-up ends the task");
        Ok(())
    }
}
