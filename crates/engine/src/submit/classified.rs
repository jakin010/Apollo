use std::time::{Duration, Instant};

use apollo_storage::dto::Freed;

use crate::Submitted;

/// What a submission gave: its task, and the claim it was stored with when it
/// started at once.
#[derive(Debug)]
pub(crate) struct Classified {
    pub(crate) id: String,
    /// The task was stored before, by an earlier submission of the request.
    pub(crate) existing: bool,
    /// `None` for an existing task, and for one that waits in the line.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests read it"))]
    pub(crate) claim: Option<Claim>,
}

/// A claim on a task that its run goes on under.
#[derive(Debug, Clone)]
pub(crate) struct Claim {
    pub(crate) token: String,
    /// Taken before the claim's write was sent, so the lease is never thought to
    /// last longer than it does.
    pub(crate) claimed_at: Instant,
    /// How the task goes back into the line when it is given back.
    pub(crate) freed: Freed,
    /// How long the task may still take, from the write on.
    pub(crate) ends_in: Option<Duration>,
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
