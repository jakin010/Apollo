use apollo_domain::task::Task;
use apollo_storage::dto::{EndReason, WaitingTask};
use apollo_storage::{Holder, StorageError, TaskLease};

use super::Scheduler;
use crate::error::EngineError;
use crate::maintenance::{CleanUpRuns, EndCause};
use crate::runner::RunEnd;

impl Scheduler {
    /// Takes the waiting `task`, whose cancel is stored, to its end and
    /// finishes it as cancelled. `row` is its stored row, read before. `false`
    /// when somebody took or ended it first, or when its claim ran out before
    /// the finish.
    ///
    /// A main that dies in between leaves a claim that runs out; the clean-up
    /// then ends the task.
    pub(crate) async fn end_cancelled(
        &self, row: &Task, task: &WaitingTask,
    ) -> Result<bool, EngineError> {
        let shared = &self.shared;
        let token = uuid::Uuid::new_v4().to_string();
        let holder = Holder::Main {
            name: shared.node.clone(),
            process: shared.process.clone(),
        };
        let lease = TaskLease {
            token: &token,
            holder: &holder,
            ttl: shared.lease_ttl,
        };
        let take = shared
            .store
            .take_to_end(task, &lease, EndReason::Cancelled)
            .await;
        match take {
            Ok(Some(_)) => {}
            // Others wrote it at the same moment.
            Ok(None) | Err(StorageError::Contended(_)) => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        let end = RunEnd::Cancelled;
        let ended = self
            .end(row, &token, end, &task.place, EndCause::Cancelled)
            .await?;
        Ok(ended.is_some())
    }
}
