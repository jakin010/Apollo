use apollo_domain::TaskState;
use apollo_storage::Delivery;

use super::plan_run::{PlanRun, RunEnd};
use crate::admission::Admission;
use crate::error::EngineError;

/// The version of the thresholds a run works `triggered` and segments out
/// with. In M1 the ThresholdSet is the config's `trigger`s, at version 0;
/// stored thresholds and their versions come with M4.
pub(crate) const THRESHOLD_VERSION: u64 = 0;

impl PlanRun<'_> {
    /// Finishes the task as its run `end`ed, under the run's fence, and gives
    /// back the places it holds in `admission` on this node, whatever the
    /// outcome: the run here is over.
    ///
    /// `Done` finishes it `Completed`, `Failed` as `Failed` with the error of
    /// the step that failed, `Cancelled` as `Cancelled`; a `Lost` run writes
    /// nothing. The finish stores [`THRESHOLD_VERSION`] and the task's one
    /// FINISHED event, as `delivery` says, in the same transaction. Its
    /// results' `triggered` were worked out from the run's `Live`, the
    /// ThresholdSet that version names, as each was written; a finished slot
    /// keeps them.
    ///
    /// Returns the state written, or `None` when nothing was: the run was
    /// lost, the task had finished already (another run, or a cancel), or
    /// the claim is no longer the run's. The first finish wins, so a task
    /// gets one FINISHED event however often it is finished.
    pub(crate) async fn finish(
        &self, end: RunEnd, admission: &Admission, delivery: Delivery<'_>,
    ) -> Result<Option<TaskState>, EngineError> {
        let finished = self.finish_task(end, delivery).await;
        admission.release(&self.task.id);
        finished
    }

    async fn finish_task(
        &self, end: RunEnd, delivery: Delivery<'_>,
    ) -> Result<Option<TaskState>, EngineError> {
        let (state, error) = match end {
            RunEnd::Done { .. } => (TaskState::Completed, None),
            RunEnd::Failed(error) => (TaskState::Failed, Some(error)),
            RunEnd::Cancelled => (TaskState::Cancelled, None),
            RunEnd::Lost => return Ok(None),
        };
        let task_id = self.task.id.as_str();
        let written = self
            .store
            .finish_task(
                task_id,
                state,
                error.as_ref(),
                Some(THRESHOLD_VERSION),
                self.fence,
                delivery,
            )
            .await?;
        if !written {
            tracing::info!(
                task = %task_id, state = state.as_str(),
                "task already finished, or its claim is gone; not finishing it"
            );
        }
        Ok(written.then_some(state))
    }
}
