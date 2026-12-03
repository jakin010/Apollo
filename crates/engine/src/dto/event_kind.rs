/// What a [`TaskEvent`](super::TaskEvent) reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// The task moved on but has not finished.
    Progress,
    /// The task is completed, failed or cancelled.
    Finished,
}
