use std::time::Duration;

use super::Holder;

/// A claim to write with a task of the line. [`Lease`](super::Lease) is the
/// one of today's functions, which know no helper.
#[derive(Debug, Clone, Copy)]
pub struct TaskLease<'a> {
    /// The claim: fences the runner's writes.
    pub token: &'a str,
    pub holder: &'a Holder,
    /// How long the claim lasts unless renewed.
    pub ttl: Duration,
}

impl TaskLease<'_> {
    pub(crate) fn ttl_ms(&self) -> i64 {
        self.ttl.as_millis() as i64
    }
}
