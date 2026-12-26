use super::WaitingTask;

/// Why a waiting task is taken only to finish it, for
/// [`LineStore::take_to_end`](crate::LineStore::take_to_end).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// Its cancel was requested.
    Cancelled,
    /// Its end time has passed.
    Overdue,
    /// Nobody can run it: tied to a main that is gone, of a model or judge
    /// nobody knows, or without a place that is left.
    Unrunnable,
}

impl EndReason {
    /// The `changes` with which `task` may be taken to its end although no
    /// cancel is asked and its end time hasn't come. `None` where one of the
    /// two is the reason: the database checks those itself.
    pub(crate) fn unrunnable_at(self, task: &WaitingTask) -> Option<i64> {
        match self {
            Self::Cancelled | Self::Overdue => None,
            Self::Unrunnable => Some(task.changes),
        }
    }
}
