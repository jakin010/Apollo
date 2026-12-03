//! Startup recovery.

use std::time::Duration;

use apollo_domain::{Task, TaskError, TaskState};

use super::joined;
use super::lease::{MAX_RESUME_ATTEMPTS, Scope};
use crate::error::EngineError;
use crate::ext::TaskExt;
use crate::{Engine, Phase};

impl Engine {
    /// Startup recovery, run once before serving:
    /// 1. re-fire webhooks stranded by a crash between terminal-state and
    ///    delivery: on a shared database the ones nobody is delivering, and
    ///    one lease later (settled by then) also those whose claim lapsed, so
    ///    a crash's events are sent even with `redelivery_secs = 0`;
    /// 2. take over the unfinished tasks this instance may: on SQLite (one
    ///    process per database) every one; on a shared database the ones nobody
    ///    holds, and, from then on, every third of the lease, also the ones
    ///    whose holder stopped renewing its lease. A takeover of a claim that
    ///    was never handed back counts a resume attempt, failing the task once
    ///    it exceeds [`MAX_RESUME_ATTEMPTS`] (poison-task guard). A graceful
    ///    stop hands claims back (see [`Engine::hand_back`]), so it counts
    ///    none, unless the database doesn't answer within
    ///    [`HAND_BACK_LIMIT`](crate::HAND_BACK_LIMIT) or a second signal
    ///    stops a start without the hand-back: those claims lapse, and each
    ///    counts one.
    ///
    /// Returns the number of tasks taken over now.
    ///
    /// It runs in a task of its own, so a caller that stops waiting (a stop
    /// during startup drops this call) cuts no claim or write short:
    /// recovery goes on to its next safe point, as a takeover pass does once
    /// draining, and the hand-back waits for it.
    pub async fn recover(&self) -> Result<usize, EngineError> {
        let engine = self.clone();
        joined(tokio::spawn(async move { engine.recover_here().await })).await
    }

    async fn recover_here(&self) -> Result<usize, EngineError> {
        self.redeliver_pending().await;
        if self.inner.storage.shared() {
            // Once settled, also those whose claim lapsed, until none is left
            // (a pass takes a limited number), whatever `redelivery_secs` is.
            let engine = self.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(engine.renew_every());
                tick.tick().await;
                let mut tries = 0;
                loop {
                    tick.tick().await;
                    // Drained by hand: wait for the undrain. A stop still
                    // ends it below.
                    let lc = engine.lifecycle();
                    if lc.drained() && lc.phase() < Phase::Draining {
                        continue;
                    }
                    if !engine.settled() {
                        tries += 1;
                        // Out of touch for long: the redelivery loop (or
                        // the next start) takes over.
                        if tries > 30 {
                            return;
                        }
                        continue;
                    }
                    if !engine.redeliver_pending().await {
                        // Drained by hand meanwhile: not done, so wait for
                        // the undrain.
                        if lc.drained() && lc.phase() < Phase::Draining {
                            continue;
                        }
                        return;
                    }
                }
            });
        }

        // Remove orphaned upload files: left by a task that finished but
        // crashed before its upload was deleted. Every unfinished task in the
        // database keeps its file, and young files are kept anyway.
        let tasks = self.inner.storage.load_incomplete_tasks().await?;
        for task in &tasks {
            self.note_uploads(task);
        }
        let keep = tasks.iter().flat_map(TaskExt::upload_paths).collect();
        self.sweep_uploads(keep).await;

        // As long as `[database].timeout` says, like opening the database.
        let limit = match self.config().database.timeout {
            0 => None,
            secs => Some(Duration::from_secs(secs.into())),
        };
        let resumed = self.take_over(Scope::All, limit).await?;
        if self.inner.storage.shared() {
            self.spawn_takeover();
        }
        Ok(resumed)
    }

    /// Fail a task that keeps crashing the process: mark it failed, fail each
    /// unfinished item (so the wire reports an error and the webhook fires), and
    /// let the rollup remove its staged upload. Called on the claim's run
    /// handle, so its writes are fenced.
    pub(crate) async fn fail_poison_task(&self, task: &Task) -> Result<(), EngineError> {
        if !self
            .inner
            .storage
            .set_task_state(&task.id, TaskState::Failed, self.fence())
            .await?
        {
            // It finished meanwhile (elsewhere). If it was cancelled, its
            // items still finish, as cancelled; otherwise they ended already.
            if let Some(now) = self.inner.storage.get_task(&task.id).await?
                && now.state == TaskState::Cancelled
            {
                for (idx, item) in now.items.iter().enumerate() {
                    if !item.state.is_terminal() {
                        self.cancel_item(&task.id, idx).await;
                    }
                }
            }
            return Ok(());
        }
        let err = TaskError::internal(format!(
            "task interrupted by {MAX_RESUME_ATTEMPTS} crashes; giving up"
        ));
        for (idx, item) in task.items.iter().enumerate() {
            if !item.state.is_terminal() {
                self.fail_item(&task.id, idx, item, err.clone()).await;
            }
        }
        // Covers a task whose items were all already terminal.
        self.rollup_task_state(&task.id).await;
        Ok(())
    }
}
