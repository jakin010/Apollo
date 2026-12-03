/// Tasks in storage by state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskCounts {
    pub queued: u64,
    pub processing: u64,
    pub completed: u64,
    pub failed: u64,
    pub cancelled: u64,
    /// Tombstones of tasks deleted with `DeleteTask`, until retention
    /// removes them.
    pub deleted: u64,
}
