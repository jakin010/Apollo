use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{Item, ItemState, TaskError, TaskState};

/// The longest a `Classify` may wait for its task (`wait_seconds`).
pub const MAX_WAIT_SECONDS: u32 = 300;

/// A unit of work: one or more inputs submitted together under a single id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub state: TaskState,
    /// Aligned to the submitted inputs.
    pub items: Vec<Item>,
    /// Subject (`sub` claim) of the token that submitted the task; only that
    /// subject (or an admin) may read or cancel it. `None` when the task was
    /// submitted with authentication disabled.
    #[serde(default)]
    pub owner: Option<String>,
    /// The client's metadata, echoed back on the task and in webhooks.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// The client's idempotency key: a resubmission with the same key (by the
    /// same owner) returns this task.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Unix seconds. Set by storage when the task is created / last written /
    /// reached a terminal state; ignored when creating a task.
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
}

impl Task {
    /// A freshly submitted task: queued, with no metadata or idempotency key
    /// (set those fields directly if needed). Storage fills in the timestamps.
    pub fn new(id: impl Into<String>, items: Vec<Item>, owner: Option<String>) -> Self {
        Self {
            id: id.into(),
            state: TaskState::Queued,
            items,
            owner,
            metadata: BTreeMap::new(),
            request_id: None,
            created_at: 0,
            updated_at: 0,
            finished_at: None,
        }
    }

    /// The task state implied by its items: once every item is terminal, `Failed`
    /// when every item failed and `Completed` otherwise; until then `Processing`.
    /// The single source of truth for the task-completion invariant — the
    /// scheduler rolls the task up through this as each item finishes.
    pub fn state_from_items(&self) -> TaskState {
        if !self.items.iter().all(|it| it.state.is_terminal()) {
            TaskState::Processing
        } else if !self.items.is_empty()
            && self.items.iter().all(|it| it.state == ItemState::Failed)
        {
            TaskState::Failed
        } else {
            TaskState::Completed
        }
    }

    /// Why the task failed: its (first) failed item's error.
    pub fn error(&self) -> Option<&TaskError> {
        if self.state != TaskState::Failed {
            return None;
        }
        self.items
            .iter()
            .filter(|it| it.state == ItemState::Failed)
            .find_map(|it| it.error.as_ref())
    }
}
