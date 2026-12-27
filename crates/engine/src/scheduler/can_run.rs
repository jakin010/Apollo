//! Whether this main can run a waiting task now.

use std::sync::Arc;

use apollo_domain::cancel::CancelToken;
use apollo_domain::task::{RunProfile, Task, TaskKind};
use apollo_storage::dto::WaitingTask;
use apollo_storage::{Fence, StorageError};

use super::Scheduler;
use super::line::{CanRun, Needed, Needs};
use super::model_counts::{ModelHold, NoModel};
use crate::error::EngineError;
use crate::live::Live;
use crate::runner::StoredRevision;

impl Scheduler {
    /// Whether this main can run `task` now: its judge is configured here and
    /// the database accepts the subject secret, and the models of its next
    /// stage are here and below their `max_pending`. A yes counts the task for
    /// every model of its plan, until the hold in it drops.
    ///
    /// Its revision is read once for all tasks that run it. Its stored results
    /// are read only when a model of its plan is missing or full, since only
    /// then it matters which stage is next; `needs` keeps what they said, and
    /// says how many more may be read.
    ///
    /// A task that can't run anywhere (its revision isn't stored or can't be
    /// read, or it names no judge) is a yes: its run fails it. An error is the
    /// store's failing. Every read that fails counts as one of those a walk may
    /// make.
    pub(super) async fn can_run(
        &self, task: &WaitingTask, needs: &mut Needs,
    ) -> Result<CanRun, EngineError> {
        let live = self.live();
        if task.kind == TaskKind::Judge {
            let Some(judge) = &task.judge else {
                return Ok(CanRun::Yes(ModelHold::default()));
            };
            if live.judges.get(judge).is_none() || !self.secret_accepted() {
                return Ok(CanRun::NotUntilChange);
            }
        }
        match self.has_models(&live, task, needs).await {
            Err(error) if Self::fails_the_task(&error) => {
                tracing::warn!(task = %task.id, %error, "a task can't run anywhere; its run will fail it");
                Ok(CanRun::Yes(ModelHold::default()))
            }
            answer => answer,
        }
    }

    async fn has_models(
        &self, live: &Arc<Live>, task: &WaitingTask, needs: &mut Needs,
    ) -> Result<CanRun, EngineError> {
        // What a read of its revision and results asks for; the rest of the
        // row isn't known here.
        let row = Task {
            judge: task.judge.clone(),
            ..Task::new(
                &task.id,
                task.kind,
                &task.revision,
                RunProfile::Normal,
                None,
            )
        };
        let cancel = CancelToken::new();
        let reading = self.task_run(Arc::clone(live), &row, Fence::Unchecked, &cancel);
        let revision: Arc<StoredRevision> = match self.shared.revisions.get(&task.revision) {
            Some(revision) => revision,
            None => {
                let read = reading.revision().await;
                let read = read.inspect_err(|_| needs.count_read())?;
                self.shared.revisions.keep(&task.revision, read)
            }
        };
        let models = revision.models();
        let counts = &self.shared.models;
        if let Ok(hold) = counts.hold(live, &models, &models) {
            return Ok(CanRun::Yes(hold));
        }
        let needed = match needs.of(task, live.generation) {
            Some(needed) => needed.clone(),
            None if !needs.may_read() => return Ok(CanRun::Unread),
            None => {
                needs.count_read();
                let needed = match reading.next_models(&revision).await {
                    Ok(models) => Needed::Models(models),
                    // Every read would say so again.
                    Err(EngineError::Storage(error @ StorageError::Serde(_))) => {
                        tracing::warn!(task = %task.id, %error, "the stored results of a waiting task can't be read; leaving it");
                        Needed::Unreadable
                    }
                    Err(error) => return Err(error),
                };
                // Whether a judge's finished screens still count depends on the
                // models here, so what it needs holds for this snapshot only.
                let only_for = (task.kind == TaskKind::Judge).then_some(live.generation);
                needs.keep(task, needed.clone(), only_for);
                needed
            }
        };
        let Needed::Models(needed) = needed else {
            return Ok(CanRun::NotUntilChange);
        };
        Ok(match counts.hold(live, &models, &needed) {
            Ok(hold) => CanRun::Yes(hold),
            Err(NoModel::Missing) => CanRun::NotUntilChange,
            Err(NoModel::Full) => CanRun::NotNow,
        })
    }
}
