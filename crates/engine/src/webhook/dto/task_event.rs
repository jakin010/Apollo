use apollo_domain::task::Task;

use crate::dto::EventKind;

/// One webhook notification: the task as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskEvent {
    pub kind: EventKind,
    pub task: Task,
    /// Delivery attempt for this event, from 1 (counted again by each
    /// delivery that takes it up).
    pub attempt: u32,
}
