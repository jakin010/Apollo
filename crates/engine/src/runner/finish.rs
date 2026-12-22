use apollo_domain::task::TaskKind;
use apollo_domain::{Input, TaskState};
use apollo_storage::{Delivery, Finish, Finished, TaskSpec};

use super::plan_run::RunEnd;
use super::task_run::TaskRun;
use crate::admission::Admission;
use crate::error::EngineError;
use crate::uploads::Uploads;

/// The version of the thresholds a run works `triggered` and segments out
/// with. In M1 the ThresholdSet is the config's `trigger`s, at version 0;
/// stored thresholds and their versions come with M4.
pub(crate) const THRESHOLD_VERSION: u64 = 0;

impl TaskRun<'_> {
    /// Finishes the task as its run `end`ed, under the run's fence, and gives
    /// back the places it holds in `admission` on this node, whatever the
    /// outcome: the run here is over.
    ///
    /// `Done` finishes it `Completed`, `Failed` as `Failed` with the error of
    /// the step that failed, `Cancelled` as `Cancelled`; a `Lost` run writes
    /// nothing. `Expired` finishes it `Failed` with the deadline's error, or
    /// `Cancelled` when a cancel was stored first, also one this run hasn't
    /// learnt of; a cancel that comes later finds the task finished. The finish
    /// stores a Classify's [`THRESHOLD_VERSION`] (a judge's thresholds are in
    /// its policy) and the task's one FINISHED event, as `delivery` says, in
    /// the same transaction. Its results' `triggered` were worked out from the
    /// run's `Live`, the ThresholdSet that version names, as each was written;
    /// a finished slot keeps them.
    ///
    /// Returns the state written, or `None` when nothing was: the run was
    /// lost, the task had finished already (another run, or a cancel), or
    /// the claim is no longer the run's. The first finish wins, so a task
    /// gets one FINISHED event however often it is finished.
    ///
    /// Once the finish is written, whatever the state, the task's upload is
    /// removed when it is staged in this node's upload folder: the run has
    /// stopped reading it, and nothing reads it again. One left behind (a
    /// finish not written here, or a removal that failed) goes with the
    /// hourly sweep.
    pub(crate) async fn finish(
        &self, end: RunEnd, admission: &Admission, delivery: Delivery<'_>,
    ) -> Result<Option<TaskState>, EngineError> {
        let finished = self.finish_task(end, delivery).await;
        admission.release(&self.task.id);
        if let Ok(Some(_)) = finished {
            self.remove_upload().await;
        }
        finished
    }

    /// Removes the finished task's upload, if it has one staged here.
    async fn remove_upload(&self) {
        let task_id = self.task.id.as_str();
        match self.store.task_input(task_id).await {
            Ok(Some(stored)) => {
                if let TaskSpec::Input(Input::Bytes { path, .. }) = &stored.input {
                    Uploads::new(self.uploads.to_path_buf()).remove(task_id, path);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(task = %task_id, %error, "could not read a finished task's input to remove its upload");
            }
        }
    }

    async fn finish_task(
        &self, end: RunEnd, delivery: Delivery<'_>,
    ) -> Result<Option<TaskState>, EngineError> {
        let expired = matches!(end, RunEnd::Expired(_));
        let (state, error) = match end {
            RunEnd::Done { .. } => (TaskState::Completed, None),
            RunEnd::Failed(error) | RunEnd::Expired(error) => (TaskState::Failed, Some(error)),
            RunEnd::Cancelled => (TaskState::Cancelled, None),
            RunEnd::Lost => return Ok(None),
        };
        let task_id = self.task.id.as_str();
        let mut finish = Finish {
            error,
            threshold_version: match self.task.kind {
                TaskKind::Classify => Some(THRESHOLD_VERSION),
                TaskKind::Judge => None,
            },
            unless_cancelled: expired,
            ..Finish::new(state)
        };
        let mut finished = self
            .store
            .finish_task(task_id, self.fence, delivery, &finish)
            .await?;
        if finished == Finished::CancelRequested {
            tracing::info!(task = %task_id, "the task was cancelled before its deadline's failure was stored; finishing it cancelled");
            finish = Finish {
                threshold_version: finish.threshold_version,
                ..Finish::new(TaskState::Cancelled)
            };
            finished = self
                .store
                .finish_task(task_id, self.fence, delivery, &finish)
                .await?;
        }
        let written = finished == Finished::Written;
        if !written {
            tracing::info!(
                task = %task_id, state = finish.state.as_str(),
                "task already finished, or its claim is gone; not finishing it"
            );
        }
        Ok(written.then_some(finish.state))
    }
}
