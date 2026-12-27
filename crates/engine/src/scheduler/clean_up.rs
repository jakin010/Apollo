//! What the clean-up asks of the part that runs tasks.

use std::collections::HashSet;

use apollo_domain::TaskState;
use apollo_domain::cancel::CancelToken;
use apollo_domain::place::Place;
use apollo_domain::task::{RunProfile, Task};
use apollo_storage::Fence;
use apollo_storage::dto::{WaitingKind, WaitingTask};
use async_trait::async_trait;

use super::Scheduler;
use crate::error::EngineError;
use crate::ext::WaitingTaskExt;
use crate::maintenance::{CleanUpRuns, EndCause, Known};
use crate::runner::RunEnd;

#[async_trait]
impl CleanUpRuns for Scheduler {
    fn held_tokens(&self) -> HashSet<String> {
        let mut tokens: HashSet<String> = self.runs().iter().map(|run| run.token.clone()).collect();
        // Given back late, so no crash.
        tokens.extend(
            self.shared
                .hand_back()
                .iter()
                .map(|held| held.token.clone()),
        );
        tokens
    }

    fn known(&self) -> Known {
        Known::of(&self.live())
    }

    async fn models(&self, kind: &WaitingKind) -> Result<Vec<String>, EngineError> {
        // A revision is read the same for all its tasks.
        let row = Task {
            judge: kind.judge.clone(),
            ..Task::new("", kind.kind, &kind.revision, RunProfile::Normal, None)
        };
        let cancel = CancelToken::new();
        let reading = self.task_run(self.live(), &row, Fence::Unchecked, &cancel);
        Ok(self.stored_revision(&reading).await?.models())
    }

    async fn next_models(&self, task: &WaitingTask) -> Result<Vec<String>, EngineError> {
        let (row, cancel) = (task.as_task(), CancelToken::new());
        let reading = self.task_run(self.live(), &row, Fence::Unchecked, &cancel);
        let revision = self.stored_revision(&reading).await?;
        reading.next_models(&revision).await
    }

    async fn end(
        &self, task: &Task, token: &str, end: RunEnd, place: &Place, cause: EndCause,
    ) -> Result<Option<TaskState>, EngineError> {
        let cancel = CancelToken::new();
        let run = self.task_run(self.live(), task, Fence::Claim(token), &cancel);
        let state = self.store_end(&run, end).await?;
        if let Some(state) = state {
            tracing::info!(
                task = %task.id, state = state.as_str(), %place, cause = cause.as_str(),
                "ended a task outside its run"
            );
        }
        Ok(state)
    }
}
