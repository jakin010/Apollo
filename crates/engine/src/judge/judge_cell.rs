use std::sync::atomic::{AtomicU64, Ordering};

use apollo_domain::TaskState;

/// What a judge counts for as long as the process runs: every snapshot that
/// has the judge shares it.
#[derive(Debug, Default)]
pub(crate) struct JudgeCell {
    done: AtomicU64,
    failed: AtomicU64,
    cancelled: AtomicU64,
    deadline_misses: AtomicU64,
}

impl JudgeCell {
    /// Counts a task whose finish as `state` this instance wrote, `expired`
    /// when its run ended for its deadline. Only a failure is then a miss: a
    /// cancel stored before it wins.
    pub(crate) fn count_finish(&self, state: TaskState, expired: bool) {
        let outcome = match state {
            TaskState::Completed => &self.done,
            TaskState::Failed => &self.failed,
            TaskState::Cancelled => &self.cancelled,
            TaskState::Queued | TaskState::Processing | TaskState::Deleted => return,
        };
        outcome.fetch_add(1, Ordering::Relaxed);
        if expired && state == TaskState::Failed {
            self.deadline_misses.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    pub(crate) fn failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    pub(crate) fn cancelled(&self) -> u64 {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub(crate) fn deadline_misses(&self) -> u64 {
        self.deadline_misses.load(Ordering::Relaxed)
    }
}
