use apollo_domain::TaskState;

/// A task's FINISHED event that is not delivered yet, from
/// [`OutboxStore`](crate::store::OutboxStore): one per task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingEvent {
    pub task_id: String,
    /// The state the task finished in.
    pub state: TaskState,
}
