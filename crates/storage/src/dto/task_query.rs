use apollo_domain::TaskState;

use super::TaskCursor;

/// Which tasks [`TaskStore::list_tasks`](crate::TaskStore::list_tasks) returns.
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
