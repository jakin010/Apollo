use serde::{Deserialize, Serialize};

use super::{Task, TaskState};

/// How far a task has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub state: TaskState,
    /// Steps over units that are done, failed, skipped or cancelled.
    pub steps_done: u32,
    /// Every step over every unit of the task's results.
    pub steps_total: u32,
    /// Tasks that wait before this one for the same place and in the same
    /// class; 0 for one that doesn't wait.
    pub queue_position: u32,
}

impl Progress {
    pub fn new(task: &Task, queue_position: u32) -> Self {
        let done = task
            .results
            .iter()
            .filter(|result| result.state.is_finished())
            .count();
        Self {
            state: task.state,
            steps_done: saturating_u32(done),
            steps_total: saturating_u32(task.results.len()),
            queue_position,
        }
    }
}

fn saturating_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}
