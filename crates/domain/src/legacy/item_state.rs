use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::task::ParseStateError;

/// Lifecycle state of one input within a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemState {
    Queued,
    Processing,
    /// A previous attempt failed but retries remain under the configured cap, so
    /// the item is queued to run again.
    Retrying,
    Completed,
    Failed,
    /// Cancelled by a client request before completing.
    Cancelled,
}

impl ItemState {
    /// The stable lowercase token used to persist this state.
    pub fn as_str(self) -> &'static str {
        match self {
            ItemState::Queued => "queued",
            ItemState::Processing => "processing",
            ItemState::Retrying => "retrying",
            ItemState::Completed => "completed",
            ItemState::Failed => "failed",
            ItemState::Cancelled => "cancelled",
        }
    }

    /// Whether an item in this state is finished (its finished webhook is due).
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            ItemState::Completed | ItemState::Failed | ItemState::Cancelled
        )
    }
}

impl FromStr for ItemState {
    type Err = ParseStateError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => ItemState::Queued,
            "processing" => ItemState::Processing,
            "retrying" => ItemState::Retrying,
            "completed" => ItemState::Completed,
            "failed" => ItemState::Failed,
            "cancelled" => ItemState::Cancelled,
            _ => {
                return Err(ParseStateError::new("item", s));
            }
        })
    }
}
