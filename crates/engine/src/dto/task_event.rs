use apollo_domain::Task;

use super::EventKind;

/// One webhook notification: the task as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskEvent {
    pub kind: EventKind,
    pub task: Task,
    /// Delivery attempt for this event, from 1 (counted again after a restart).
    pub attempt: u32,
}
