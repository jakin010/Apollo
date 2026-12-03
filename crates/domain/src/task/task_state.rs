use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::ParseStateError;

/// Lifecycle state of a whole task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskState {
    Queued,
    Processing,
    /// Every item reached a terminal state (not necessarily success).
    Completed,
    /// Failed before any item could run.
    Failed,
    /// Cancelled by a client request before completing.
    Cancelled,
    /// Its data was removed by a client (`DeleteTask`): a tombstone keeping
    /// only the id, owner, request id and timestamps, so the request id is
    /// not run again until retention forgets it.
    Deleted,
}

impl TaskState {
    /// The stable lowercase token used to persist this state.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Queued => "queued",
            TaskState::Processing => "processing",
            TaskState::Completed => "completed",
            TaskState::Failed => "failed",
            TaskState::Cancelled => "cancelled",
            TaskState::Deleted => "deleted",
        }
    }

    /// Whether a task in this state is finished (it gets a `finished_at`). A
    /// deleted task (a tombstone) is terminal too: nothing about it changes
    /// any more.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Deleted
        )
    }
}

impl FromStr for TaskState {
    type Err = ParseStateError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => TaskState::Queued,
            "processing" => TaskState::Processing,
            "completed" => TaskState::Completed,
            "failed" => TaskState::Failed,
            "cancelled" => TaskState::Cancelled,
            "deleted" => TaskState::Deleted,
            _ => {
                return Err(ParseStateError::new("task", s));
            }
        })
    }
}
