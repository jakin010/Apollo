use std::collections::BTreeMap;
use std::fmt;

use apollo_domain::task::Task;

use crate::dto::EventKind;

/// One webhook notification: the task as it is now.
#[derive(Clone, PartialEq)]
pub struct TaskEvent {
    pub kind: EventKind,
    pub task: Task,
    /// Delivery attempt for this event, from 1 (counted again by each
    /// delivery that takes it up).
    pub attempt: u32,
    /// What the client sent with a Judge to get back here only. Empty in a
    /// PROGRESS event and for a Classify.
    pub passthrough: BTreeMap<String, String>,
}

// The passthrough is the client's, its keys too: only the number of entries is
// shown.
impl fmt::Debug for TaskEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            kind,
            task,
            attempt,
            passthrough,
        } = self;
        f.debug_struct("TaskEvent")
            .field("kind", kind)
            .field("task", task)
            .field("attempt", attempt)
            .field("passthrough", &passthrough.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::task::{RunProfile, TaskKind};

    use super::*;

    #[test]
    fn debug_shows_the_number_of_passthrough_and_metadata_entries_not_their_keys_or_values() {
        let entry = || BTreeMap::from([("k3y".to_string(), "valu3".to_string())]);
        let mut task = Task::new("t1", TaskKind::Judge, "rev", RunProfile::Normal, None);
        task.metadata = entry();
        let event = TaskEvent {
            kind: EventKind::Finished,
            task,
            attempt: 1,
            passthrough: entry(),
        };
        let shown = format!("{event:?}");
        assert!(shown.contains("metadata: 1"), "{shown}");
        assert!(shown.ends_with("attempt: 1, passthrough: 1 }"), "{shown}");
        assert!(!shown.contains("k3y"), "{shown}");
        assert!(!shown.contains("valu3"), "{shown}");
    }
}
