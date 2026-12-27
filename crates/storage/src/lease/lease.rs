use std::time::Duration;

use super::Holder;

/// A claim to write with a task: who holds it, and for how long.
#[derive(Debug, Clone, Copy)]
pub struct Lease<'a> {
    /// The claim: fences the runner's writes.
    pub token: &'a str,
    pub holder: &'a Holder,
    /// How long the claim lasts unless renewed.
    pub ttl: Duration,
}

impl Lease<'_> {
    pub(crate) fn ttl_ms(&self) -> i64 {
        self.ttl.as_millis() as i64
    }
}
