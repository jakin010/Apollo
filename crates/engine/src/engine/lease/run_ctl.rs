use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use apollo_storage::Held;

/// One run of a task by this process.
pub(crate) struct RunCtl {
    pub(crate) task_id: String,
    /// The claim: fences the run's writes.
    pub(crate) token: String,
    /// Stops the run's items at their next checkpoint (a cancel).
    pub(crate) cancel: Arc<AtomicBool>,
    /// The claim is gone (taken over, or handed back on a stop), or no renewal
    /// was confirmed in time: the run writes nothing more.
    pub(super) lost: AtomicBool,
    /// When the last renewal known to have held this claim (or the claim's own
    /// write) was sent: on the database's clock the lease lasts at least
    /// `lease_ttl` from then.
    pub(super) confirmed: std::sync::Mutex<Instant>,
}

impl RunCtl {
    pub(crate) fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    pub(crate) fn confirmed(&self) -> Instant {
        *self
            .confirmed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A renewal sent at `sent` held the claim.
    pub(crate) fn confirm(&self, sent: Instant) {
        let mut confirmed = self
            .confirmed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *confirmed = (*confirmed).max(sent);
    }

    pub(super) fn held(&self) -> Held {
        Held {
            task_id: self.task_id.clone(),
            token: self.token.clone(),
        }
    }
}
