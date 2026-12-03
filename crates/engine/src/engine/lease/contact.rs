//! Whether the database answers.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::Engine;

impl Engine {
    /// Note whether the database answered, for [`Engine::settled`] and the
    /// database contact the load sampler reports.
    pub(crate) fn connected(&self, ok: bool) {
        if ok {
            let at = self.inner.epoch.elapsed().as_millis() as u64;
            self.inner.last_ok.fetch_max(at, Ordering::Relaxed);
        }
        let mut since = self
            .inner
            .connected_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match (ok, *since) {
            (true, None) => *since = Some(Instant::now()),
            (false, _) => *since = None,
            _ => {}
        }
    }

    /// When the database last answered (when the engine was built, until it
    /// does).
    pub(crate) fn last_ok(&self) -> Instant {
        let ms = self.inner.last_ok.load(Ordering::Relaxed);
        self.inner.epoch + Duration::from_millis(ms)
    }

    /// Whether this instance has been in touch with the database for a whole
    /// lease, so a lease that lapsed meanwhile really lapsed (not just while
    /// the database was out of reach for everyone).
    pub(crate) fn settled(&self) -> bool {
        self.inner
            .connected_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|t| t.elapsed() >= self.inner.lease_ttl)
    }
}
