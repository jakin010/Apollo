use apollo_domain::task::Task;
use apollo_storage::dto::TaskInput;

/// A task as [`Tasks::get`](super::Tasks::get) reads it in a
/// [`TaskView`](super::TaskView).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TaskRead {
    /// With its results, one per step and unit, in plan order.
    pub(crate) task: Task,
    /// Its input, in the `Full` view only; `None` in the others, and for a
    /// task whose input is gone (a tombstone).
    pub(crate) input: Option<TaskInput>,
}
