//! Reading, cancelling and deleting tasks.

use std::sync::atomic::Ordering;

use apollo_domain::Task;
use apollo_storage::{TaskPage, TaskQuery};

use super::joined;
use crate::Engine;
use crate::error::EngineError;

impl Engine {
    /// A page of tasks (backs `ListTasks`).
    pub async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, EngineError> {
        self.within(async { Ok(self.inner.storage.list_tasks(query).await?) })
            .await
    }

    /// Fetch a task by id (backs the `GetTask` RPC, and watches).
    pub async fn get_task(&self, id: &str) -> Result<Option<Task>, EngineError> {
        self.within(async { Ok(self.inner.storage.get_task(id).await?) })
            .await
    }

    /// Request cooperative cancellation of a task (backs `CancelTask`). Idempotent:
    /// a no-op returning `Ok` if the task has already finished. In-flight items
    /// stop at the next checkpoint (between models / between sampled frames).
    pub async fn cancel(&self, task_id: &str) -> Result<(), EngineError> {
        let task = self
            .get_task(task_id)
            .await?
            .ok_or_else(|| EngineError::UnknownTask(task_id.to_string()))?;
        if task.state.is_terminal() {
            return Ok(());
        }
        // The rest runs in a task of its own, so a caller that stops waiting
        // (the database is slow to answer) doesn't cut it short between the
        // write and the signal: the task would be cancelled in the database but
        // keep running here until its next lease renewal.
        let engine = self.clone();
        let id = task_id.to_string();
        let cancelled = tokio::spawn(async move {
            // The stored state first, so an item that stops on the signal rolls
            // the task up as cancelled. Conditional: if the task finished in the
            // meantime it stays finished rather than being relabelled as
            // cancelled.
            if !engine.inner.storage.cancel_task_if_active(&id).await? {
                return Ok(());
            }
            // Then the run's signal, if it runs here; a run elsewhere learns of
            // the cancel when it next renews its lease, and one that hasn't
            // started yet when its start write finds the task cancelled.
            let run = engine
                .inner
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
                .cloned();
            if let Some(run) = run {
                run.cancel.store(true, Ordering::SeqCst);
            }
            // Items waiting for a slot stop waiting (and give back their place).
            engine.inner.cancelled.notify_waiters();
            tracing::info!(task = %id, "task cancellation requested");
            Ok(())
        });
        self.within(joined(cancelled)).await
    }

    /// Delete a task's data (backs `DeleteTask`): its results and samples, its
    /// upload when it is staged on this node, and the result-cache entries
    /// made from its content, leaving a tombstone that keeps its id, owner
    /// and request id until retention (see
    /// [`Storage::delete_task`](apollo_storage::Storage::delete_task)). A run
    /// of it here stops at once and writes nothing more: no cancelled state,
    /// no webhook. A run on another instance stops when its next lease
    /// renewal finds the claim gone (within a third of the lease), and
    /// removes the upload staged there. Returns the tombstone. Idempotent:
    /// deleting a deleted task returns it again, so a failed delete can just
    /// be repeated.
    pub async fn delete_task(&self, task_id: &str) -> Result<Task, EngineError> {
        // The rest runs in a task of its own, so a caller that stops waiting
        // doesn't cut it short between the write and stopping the run here.
        let engine = self.clone();
        let id = task_id.to_string();
        let deleted = tokio::spawn(async move {
            let deleted = match engine.inner.storage.delete_task(&id).await {
                Ok(Some(deleted)) => deleted,
                Ok(None) => return Err(EngineError::UnknownTask(id)),
                Err(e) => {
                    // It may be a tombstone already, with data left that a
                    // repeat removes: its run stops now all the same.
                    if engine.deleted(&id).await {
                        engine.stop_run(&id);
                    }
                    return Err(e.into());
                }
            };
            if deleted.deleted_now {
                engine.stop_run(&id);
                engine.remove_uploads(deleted.uploads.iter().map(std::path::PathBuf::as_path));
                tracing::info!(task = %id, cache_entries = deleted.cache_entries, "task deleted");
            }
            Ok(())
        });
        self.within(joined(deleted)).await?;
        self.get_task(task_id)
            .await?
            .ok_or_else(|| EngineError::UnknownTask(task_id.to_string()))
    }
}
