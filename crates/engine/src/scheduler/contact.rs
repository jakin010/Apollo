use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use apollo_storage::StorageError;

use crate::error::EngineError;

/// Whether this node has been in touch with the database: since when every
/// read and write of its claims (task leases and webhook delivery claims)
/// answered, `None` after one that didn't, and when one last answered. The scheduler and the outbox
/// delivery share one, so a call of either that fails unsettles both, and an
/// idle delivery still learns of an outage from the scheduler's passes.
#[derive(Default)]
pub(crate) struct Contact {
    times: Mutex<Times>,
}

#[derive(Default)]
struct Times {
    since: Option<Instant>,
    last_ok: Option<Instant>,
    /// A call has answered or failed.
    finished: bool,
}

impl Contact {
    fn times_guard(&self) -> MutexGuard<'_, Times> {
        self.times.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes whether the database answered a read or write of the claims.
    pub(crate) fn connected(&self, ok: bool) {
        let mut times = self.times_guard();
        times.finished = true;
        match (ok, times.since) {
            (true, None) => times.since = Some(Instant::now()),
            (false, _) => times.since = None,
            (true, Some(_)) => {}
        }
        if ok {
            times.last_ok = Some(Instant::now());
        }
    }

    /// `call`, waited for no longer than `limit`, and whether the database
    /// answered it noted. An answer that says no, or that this Apollo can't
    /// read, is one too.
    pub(crate) async fn call<T, E: Into<EngineError>>(
        &self, limit: Duration, call: impl Future<Output = Result<T, E>>,
    ) -> Result<T, EngineError> {
        let answer = match tokio::time::timeout(limit, call).await {
            Ok(answer) => answer.map_err(Into::into),
            Err(_) => Err(StorageError::Timeout(limit).into()),
        };
        let answered = match &answer {
            Ok(_) => true,
            Err(EngineError::Storage(error)) => matches!(
                error,
                StorageError::Corrupt(_)
                    | StorageError::Undecodable(_)
                    | StorageError::Serde(_)
                    | StorageError::State(_)
                    | StorageError::Invalid(_)
                    | StorageError::Contended(_)
                    | StorageError::DatabaseTooNew { .. }
            ),
            Err(_) => true,
        };
        self.connected(answered);
        answer
    }

    /// Since when every call has answered (`None` after one that didn't),
    /// and when one last answered, read together. Until a call first answers
    /// or fails, both count from `started`.
    pub(crate) fn times(&self, started: Instant) -> (Option<Instant>, Instant) {
        let times = self.times_guard();
        let since = if times.finished {
            times.since
        } else {
            Some(started)
        };
        (since, times.last_ok.unwrap_or(started))
    }

    /// Whether the database has answered every call for `ttl`, a whole lease.
    pub(crate) fn settled(&self, ttl: Duration) -> bool {
        self.times_guard()
            .since
            .is_some_and(|since| since.elapsed() >= ttl)
    }

    /// Counts this node as in touch with the database since `since`.
    #[cfg(test)]
    pub(crate) fn connected_since(&self, since: Instant) {
        let mut times = self.times_guard();
        times.finished = true;
        times.since = Some(since);
    }
}
