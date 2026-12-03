use apollo_engine::TaskCounts;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Tasks {
    pub queued: u64,
    pub processing: u64,
    pub completed: u64,
    pub failed: u64,
    pub cancelled: u64,
    /// Tombstones of deleted tasks (absent from older servers' reports).
    #[serde(default)]
    pub deleted: u64,
}

impl From<TaskCounts> for Tasks {
    fn from(counts: TaskCounts) -> Self {
        Self {
            queued: counts.queued,
            processing: counts.processing,
            completed: counts.completed,
            failed: counts.failed,
            cancelled: counts.cancelled,
            deleted: counts.deleted,
        }
    }
}
