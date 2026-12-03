use super::TaskCounts;

/// The counts status reads from the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredCounts {
    pub tasks: TaskCounts,
    /// Terminal items whose webhook is not yet delivered; `None` when no
    /// webhook is configured.
    pub webhooks_pending: Option<usize>,
}
