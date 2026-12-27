use super::WaitingTask;
use crate::error::{Result, StorageError};

/// What asking for a task's cancel
/// ([`TaskStore::request_cancel`](crate::TaskStore::request_cancel)) found.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelAsked {
    /// There is no such task, or it has ended. Nothing was written.
    Over,
    /// The cancel is stored. The task's holder ends it.
    Held,
    /// The cancel is stored, and nobody holds the task: the caller ends it, or
    /// else the clean-up does.
    Waits(WaitingTask),
}

impl CancelAsked {
    /// Whether the cancel is stored.
    pub fn is_stored(&self) -> bool {
        match self {
            Self::Over => false,
            Self::Held | Self::Waits(_) => true,
        }
    }

    /// From the state of the task that was marked. `waiting` reads the row of
    /// one that waits.
    pub(crate) fn from_stored(
        state: &str, waiting: impl FnOnce() -> Result<WaitingTask>,
    ) -> Result<Self> {
        match state {
            "queued" => waiting().map(Self::Waits),
            "processing" => Ok(Self::Held),
            _ => Err(StorageError::Corrupt(format!(
                "a cancel of a task in state `{state}`"
            ))),
        }
    }
}
