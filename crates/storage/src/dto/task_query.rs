use apollo_domain::TaskState;

use super::TaskCursor;

/// Which tasks [`Storage::list_tasks`](crate::Storage::list_tasks) returns.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskQuery {
    /// `Some(owner)`: only that owner's tasks (`Some(None)` = tasks submitted
    /// without authentication). `None`: everyone's.
    pub owner: Option<Option<String>>,
    /// Only these states; all but deleted ones (tombstones) when empty.
    pub states: Vec<TaskState>,
    /// Created at or after / before these unix seconds.
    pub created_after: Option<i64>,
    pub created_before: Option<i64>,
    /// Page size (at least 1).
    pub limit: usize,
    /// Continue after this task (the last one of the previous page).
    pub after: Option<TaskCursor>,
}

impl TaskQuery {
    /// Whether a task read in `state` is listed: a tombstone only when asked
    /// for by name (a task may be deleted after its row matched the query).
    pub(crate) fn lists(&self, state: TaskState) -> bool {
        state != TaskState::Deleted || self.states.contains(&TaskState::Deleted)
    }
}
