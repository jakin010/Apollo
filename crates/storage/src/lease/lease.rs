use std::time::Duration;

/// A claim to write with a task: [`TaskStore::create_task`] and
/// [`LeaseStore::claim_task`](crate::LeaseStore::claim_task).
///
/// [`TaskStore::create_task`]: crate::TaskStore::create_task
#[derive(Debug, Clone, Copy)]
pub struct Lease<'a> {
    /// The claim: fences the runner's writes.
    pub token: &'a str,
    /// The instance's node id.
    pub node: &'a str,
    /// The instance's process (one per start), for operators.
    pub process: &'a str,
    /// How long the claim lasts unless renewed.
    pub ttl: Duration,
}

impl<'a> Lease<'a> {
    /// The claim `token`, held by `node`'s `process` for `ttl`.
    pub fn new(token: &'a str, node: &'a str, process: &'a str, ttl: Duration) -> Self {
        Self {
            token,
            node,
            process,
            ttl,
        }
    }

    /// Who holds the claim, for operators: `<node>/<process>`.
    pub(crate) fn holder(&self) -> String {
        format!("{}/{}", self.node, self.process)
    }

    pub(crate) fn ttl_ms(&self) -> i64 {
        self.ttl.as_millis() as i64
    }
}
