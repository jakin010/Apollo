//! Reading, running, cancelling and deleting tasks.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use apollo_domain::{Task, TaskState};
use apollo_storage::{Renewal, TaskPage, TaskQuery};

use super::lease::Running;
use super::{Reservation, joined};
use crate::Engine;
use crate::error::EngineError;
use crate::ext::TaskExt;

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

    /// Drive one task to completion under the claim `run` holds: mark it
    /// processing, run every item concurrently (each bounded by the global
    /// semaphore), then mark it completed once all items are terminal.
    /// `reservations` holds one per item, in item order; each item gives its
    /// own back when it ends. Every write is fenced by the claim.
    pub(crate) async fn run_task(&self, task: Task, run: Running, reservations: Vec<Reservation>) {
        let task_id = task.id.clone();
        let uploads: Vec<PathBuf> = task.upload_paths().collect();
        self.run_claimed(task, run, reservations).await;
        // A task deleted meanwhile (through any instance) leaves its upload
        // here, on the node its input is local to: the deleting instance
        // could only remove its own, and the tombstone no longer names it.
        // The run has ended, so nothing reads the file any more. (A run that
        // finished its task has removed it already.)
        if uploads.iter().any(|p| p.exists()) && self.deleted(&task_id).await {
            tracing::info!(task = %task_id, "task deleted; removing its upload");
            self.remove_uploads(uploads.iter().map(std::path::PathBuf::as_path));
        }
    }

    /// Whether task `id` is deleted: a tombstone, or gone. `false` when the
    /// database can't say.
    pub(crate) async fn deleted(&self, id: &str) -> bool {
        match self.inner.storage.get_task(id).await {
            Ok(Some(task)) => task.state == TaskState::Deleted,
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(task = %id, error = %e, "could not check whether the task was deleted");
                false
            }
        }
    }

    /// [`Engine::run_task`], once its uploads are noted.
    async fn run_claimed(&self, task: Task, run: Running, reservations: Vec<Reservation>) {
        let task_id = task.id.clone();
        let n_items = task.items.len();
        // The items run on the config in effect now, even if it is reloaded
        // while they run, and write only while the claim holds.
        let runner = self.running(&run);
        let cancel = run.ctl.cancel.clone();

        // Mark it processing, unless it has finished meanwhile or isn't ours
        // any more: then there is nothing left to run. One cancelled while we
        // still hold it (through another instance, or before this run
        // registered) still has its items finish, as cancelled.
        if !cancel.load(Ordering::SeqCst) {
            let started = self
                .inner
                .storage
                .set_task_state(&task_id, TaskState::Processing, runner.fence())
                .await;
            match started {
                Ok(true) => {}
                Ok(false) => match self.renew_one(&run.ctl).await {
                    Renewal::Held(TaskState::Cancelled) => cancel.store(true, Ordering::SeqCst),
                    renewal => {
                        tracing::info!(task = %task_id, ?renewal, "task already finished, not this instance's, or its claim could not be checked; not running it");
                        // Perhaps still ours: hand it back (fenced by token).
                        if renewal != Renewal::Lost {
                            self.hand_back_later(&run.ctl);
                        }
                        // Dropping `reservations` gives every item's back.
                        return;
                    }
                },
                Err(e) => {
                    tracing::error!(task = %task_id, error = %e, "failed to mark task processing");
                    // Still ours: hand it back once the database answers.
                    self.hand_back_later(&run.ctl);
                    return;
                }
            }
        }

        let pinned = runner;
        let mut handles = Vec::with_capacity(n_items);
        debug_assert_eq!(reservations.len(), n_items);
        for ((idx, item), reservation) in task.items.into_iter().enumerate().zip(reservations) {
            let engine = pinned.clone();
            let tid = task_id.clone();
            let token = cancel.clone();
            handles.push(tokio::spawn(async move {
                engine.run_item(tid, idx, item, token, reservation).await;
            }));
        }
        for h in handles {
            if let Err(e) = h.await {
                tracing::error!(task = %task_id, error = %e, "item task panicked");
            }
        }

        // Reflect the items: a backstop in case an item task panicked before it
        // could roll up, and the point where a cancelled task's uploads are
        // removed. (A cancel wrote the task's state before signalling.) A run
        // that lost its claim writes nothing.
        pinned.rollup_task_state(&task_id).await;
        drop(run);
    }
}
