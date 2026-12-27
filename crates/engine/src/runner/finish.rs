use apollo_domain::task::TaskKind;
use apollo_domain::{Input, TaskState};
use apollo_storage::{Delivery, Fence, Finish, Finished, TaskSpec};

use super::judge_run::Outcome;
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
    /// outcome: the run here is over. A later run of the task here keeps its own.
    ///
    /// `Done` finishes it `Completed`; so does `Screened`, with its judgement,
    /// unless a result its policy needs is missing, which fails it. A source
    /// deleted before that finish lands has it judged again without the copy,
    /// so no stored judgement used a deleted one. `Failed` finishes it `Failed`
    /// with the error of the step that failed, `Cancelled` as `Cancelled`; a
    /// `Lost` run writes nothing. `Expired` finishes it `Failed` with the deadline's error, or
    /// `Cancelled` when a cancel was stored first, also one this run hasn't
    /// learnt of; a cancel that comes later finds the task finished. `Unrunnable`
    /// does the same, and so does `Crashed`, which writes nothing while the claim
    /// holds. The finish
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
        let finished = self.finish_task(end, admission, delivery).await;
        if let Fence::Claim(token) = self.fence {
            admission.release_claim(&self.task.id, token);
        }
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
        &self, end: RunEnd, admission: &Admission, delivery: Delivery<'_>,
    ) -> Result<Option<TaskState>, EngineError> {
        let task_id = self.task.id.as_str();
        let Some(mut outcome) = self.outcome(&end, admission).await? else {
            return Ok(None);
        };
        loop {
            let finish = &outcome.finish;
            let finished = self
                .store
                .finish_task(task_id, self.fence, delivery, finish);
            match finished.await? {
                Finished::Written => return Ok(Some(finish.state)),
                Finished::NotHeld => {
                    tracing::info!(
                        task = %task_id, state = finish.state.as_str(),
                        "task already finished, or its claim is gone; not finishing it"
                    );
                    return Ok(None);
                }
                Finished::CancelRequested => {
                    tracing::info!(task = %task_id, "the task was cancelled before its failure was stored; finishing it cancelled");
                    outcome = Outcome::from(Finish {
                        threshold_version: finish.threshold_version,
                        if_lapsed: finish.if_lapsed,
                        ..Finish::new(TaskState::Cancelled)
                    });
                }
                Finished::CopyGone => {
                    tracing::info!(task = %task_id, "a source was deleted while the task was judged; judging it again");
                    // It isn't judged while its copies are read again.
                    drop(outcome);
                    let Some(again) = self.outcome(&end, admission).await? else {
                        return Ok(None);
                    };
                    outcome = again;
                }
            }
        }
    }

    /// What the finish of a run that `end`ed so stores; `None` for a lost one.
    async fn outcome(
        &self, end: &RunEnd, admission: &Admission,
    ) -> Result<Option<Outcome>, EngineError> {
        let (state, error) = match end {
            RunEnd::Done { .. } => (TaskState::Completed, None),
            RunEnd::Screened(screened) => {
                let run = self.judge_run();
                return run.conclude(screened, admission).await.map(Some);
            }
            RunEnd::Failed(error)
            | RunEnd::Expired(error)
            | RunEnd::Crashed(error)
            | RunEnd::Unrunnable(error) => (TaskState::Failed, Some(error.clone())),
            RunEnd::Cancelled => (TaskState::Cancelled, None),
            RunEnd::Lost => return Ok(None),
        };
        Ok(Some(Outcome::from(Finish {
            error,
            threshold_version: match self.task.kind {
                TaskKind::Classify => Some(THRESHOLD_VERSION),
                TaskKind::Judge => None,
            },
            unless_cancelled: matches!(
                end,
                RunEnd::Expired(_) | RunEnd::Crashed(_) | RunEnd::Unrunnable(_)
            ),
            if_lapsed: matches!(end, RunEnd::Crashed(_)),
            ..Finish::new(state)
        })))
    }
}
