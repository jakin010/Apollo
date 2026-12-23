use super::Tasks;
use crate::error::EngineError;
use crate::live::Live;
use crate::scheduler::StopCause;

impl Tasks {
    /// Requests the cancel of task `task_id`. Idempotent: a no-op returning
    /// `Ok` when the task has finished (or was deleted).
    ///
    /// The cancel is stored first, in a write that touches only an
    /// unfinished task, so a task that finished meanwhile stays finished.
    /// Then a run of it here is stopped, at once while it waits for a run slot
    /// or a model's load and else at its next check (between frames, bands
    /// and windows), and finishes the task `Cancelled`. Its places in this
    /// node's admission are given back. A run elsewhere learns of the
    /// cancel at its next lease renewal; a claim taken after it finishes the
    /// task as cancelled without running it.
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
        if task.state.is_terminal() || !self.store.request_cancel(id).await? {
            return Ok(());
        }
        if let Some(run) = self.scheduler.run_of(id) {
            run.stop(StopCause::Cancelled);
        }
        self.scheduler.admission().release(id);
        tracing::info!(task = %id, "task cancellation requested");
        Ok(())
    }
}
