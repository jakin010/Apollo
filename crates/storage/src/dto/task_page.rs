use apollo_domain::Task;

use super::TaskCursor;

/// One page of [`Storage::list_tasks`](crate::Storage::list_tasks).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskPage {
    pub tasks: Vec<Task>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<TaskCursor>,
}
