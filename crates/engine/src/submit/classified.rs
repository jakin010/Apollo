use std::time::{Duration, Instant};

use crate::Submitted;

/// What a submission gave: its task, and the claim this node took
/// on it when this call stored it (the task runs under it already).
#[derive(Debug)]
pub(crate) struct Classified {
    pub(crate) id: String,
    /// The task was stored before, by an earlier submission of the request.
    pub(crate) existing: bool,
    /// `None` for an existing task.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests read it"))]
    pub(crate) claim: Option<Claim>,
}

/// The lease a node took on the task it stored: the scheduler runs the task
/// under its `token`, renewing it from `claimed_at`.
#[derive(Debug, Clone)]
pub(crate) struct Claim {
    pub(crate) token: String,
    /// Taken before the create, so the lease is never thought to last longer
    /// than it does.
    pub(crate) claimed_at: Instant,
    /// The task's input is an upload or a local file of this node: the task
    /// is pinned here.
    pub(crate) pinned_here: bool,
    /// How long the task may take from its create on; `None` for a Classify.
    pub(crate) deadline_in: Option<Duration>,
}

impl Classified {
    pub(crate) fn existing(id: String) -> Self {
        Self {
            id,
            existing: true,
            claim: None,
        }
    }
}

impl From<Classified> for Submitted {
    fn from(classified: Classified) -> Self {
        Self {
            id: classified.id,
            existing: classified.existing,
        }
    }
}
