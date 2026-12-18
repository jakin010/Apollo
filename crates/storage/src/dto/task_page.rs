use apollo_domain::task::Task;

use super::TaskCursor;

/// One page of [`TaskStore::list_tasks`](crate::store::TaskStore::list_tasks).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskPage {
    pub tasks: Vec<Task>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<TaskCursor>,
}
