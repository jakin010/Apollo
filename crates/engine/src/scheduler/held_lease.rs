use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use apollo_domain::cancel::CancelToken;
use apollo_storage::dto::Freed;
use apollo_storage::{Fence, Held};
use tokio::sync::watch;

/// Why the work under a claim was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopCause {
    /// The task was cancelled.
    Cancelled,
    /// The task's end time passed.
    Expired,
    /// The claim is gone.
    Lost,
}

/// One claim this process holds on a task, and what stops the work under it.
pub(crate) struct HeldLease {
    pub(crate) task_id: String,
    /// The claim: fences the writes of the work.
    pub(crate) token: String,
    /// How the task goes back into the line when the claim is given back.
    pub(super) freed: Freed,
    /// Stops the work at its next check. Only [`HeldLease::stop`] fires it.
    pub(crate) cancel: CancelToken,
    /// Why the work was stopped first; `None` while it wasn't.
    stop_cause: watch::Sender<Option<StopCause>>,
    /// The claim is gone (given back, freed after its lapse, or the task
    /// deleted): nothing written under it lands any more.
    lost: AtomicBool,
    /// No renewal was confirmed in time: the claim is no longer renewed, and
    /// is given back once the database answers. The work isn't stopped, so
    /// it writes no cancelled results; its writes stop landing once the claim
    /// is given back or freed.
    lapsed: AtomicBool,
    /// The work writes its end: a renewal that then finds the claim gone most
    /// likely found that write.
    ending: AtomicBool,
    /// When the last renewal known to have held the claim (or the claim's
    /// own write) was sent: on the database's clock the lease lasts at least
    /// the lease's length from then.
    confirmed: Mutex<Instant>,
}

impl HeldLease {
    /// The claim `token` on `task_id`, whose write was sent at `claimed_at`.
    /// `cancel` stops the work under it.
    pub(super) fn new(
        task_id: &str, token: String, claimed_at: Instant, freed: Freed, cancel: CancelToken,
    ) -> Self {
        Self {
            task_id: task_id.to_string(),
            token,
            freed,
            cancel,
            stop_cause: watch::Sender::new(None),
            lost: AtomicBool::new(false),
            lapsed: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            confirmed: Mutex::new(claimed_at),
        }
    }

    pub(crate) fn fence(&self) -> Fence<'_> {
        Fence::Claim(&self.token)
    }

    pub(crate) fn lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    pub(crate) fn lapsed(&self) -> bool {
        self.lapsed.load(Ordering::SeqCst)
    }

    /// Whether the claim is still renewed: neither lost nor lapsed.
    pub(crate) fn renewed(&self) -> bool {
        !self.lost() && !self.lapsed()
    }

    /// The work begins to write its end, or with `false` that write failed.
    pub(super) fn set_ending(&self, ending: bool) {
        self.ending.store(ending, Ordering::SeqCst);
    }

    pub(super) fn ending(&self) -> bool {
        self.ending.load(Ordering::SeqCst)
    }

    /// Stops the work for `cause`: its steps at their next check, its waits on
    /// [`HeldLease::stopped`] at once. The first cause stays; whether this was
    /// it.
    pub(crate) fn stop(&self, cause: StopCause) -> bool {
        self.stop_cause.send_if_modified(|first| {
            // Fired under the channel's lock, so whoever sees the cause or
            // the token sees both.
            self.cancel.cancel();
            let is_first = first.is_none();
            first.get_or_insert(cause);
            is_first
        })
    }

    /// Why the work was stopped first; `None` while it wasn't.
    pub(crate) fn stop_cause(&self) -> Option<StopCause> {
        *self.stop_cause.borrow()
    }

    /// Ends once the work was stopped, at once if it was already.
    pub(crate) async fn stopped(&self) {
        let mut cause = self.stop_cause.subscribe();
        // An error means the sender is gone, and `self` holds it.
        let _ = cause.wait_for(Option::is_some).await;
    }

    /// The claim is gone: the work stops at its next check. Whether it was
    /// held until now.
    pub(super) fn lose(&self) -> bool {
        let was_lost = self.lost.swap(true, Ordering::SeqCst);
        self.stop(StopCause::Lost);
        !was_lost
    }

    /// The task's end time passed: the work stops, and fails its task unless
    /// it was stopped before.
    pub(super) fn expire(&self) {
        if self.stop(StopCause::Expired) {
            tracing::info!(task = %self.task_id, "the task's end time passed; stopping it");
        }
    }

    /// No renewal was confirmed in time. Whether it was renewed until now.
    pub(super) fn lapse(&self) -> bool {
        !self.lapsed.swap(true, Ordering::SeqCst)
    }

    pub(crate) fn confirmed(&self) -> Instant {
        *self
            .confirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A renewal sent at `sent` held the claim: its deadline moves on, never
    /// back.
    pub(crate) fn confirm(&self, sent: Instant) {
        let mut confirmed = self
            .confirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *confirmed = (*confirmed).max(sent);
    }

    pub(super) fn held(&self) -> Held {
        Held {
            task_id: self.task_id.clone(),
            token: self.token.clone(),
        }
    }
}
