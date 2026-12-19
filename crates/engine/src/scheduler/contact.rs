use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Whether this node has been in touch with the database: since when every
/// read and write of its claims (task leases and webhook delivery claims)
/// answered, `None` after one that didn't. The scheduler and the outbox
/// delivery share one, so a call of either that fails unsettles both, and an
/// idle delivery still learns of an outage from the scheduler's passes.
#[derive(Default)]
pub(crate) struct Contact {
    since: Mutex<Option<Instant>>,
}

impl Contact {
    fn since(&self) -> MutexGuard<'_, Option<Instant>> {
        self.since.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes whether the database answered a read or write of the claims.
    pub(crate) fn connected(&self, ok: bool) {
        let mut since = self.since();
        match (ok, *since) {
            (true, None) => *since = Some(Instant::now()),
            (false, _) => *since = None,
            (true, Some(_)) => {}
        }
    }

    /// Whether the database has answered every call for `ttl`, a whole lease.
    pub(crate) fn settled(&self, ttl: Duration) -> bool {
        self.since().is_some_and(|since| since.elapsed() >= ttl)
    }

    /// Counts this node as in touch with the database since `since`.
    #[cfg(test)]
    pub(crate) fn connected_since(&self, since: Instant) {
        *self.since() = Some(since);
    }
}
