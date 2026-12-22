use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use apollo_domain::cancel::CancelToken;
use apollo_storage::{Fence, Held};

use super::scheduler::Shared;

/// One run of a task by this node, under its claim.
pub(crate) struct RunLease {
    pub(crate) task_id: String,
    /// The claim: fences the run's writes.
    pub(crate) token: String,
    /// The task's input is an upload staged on this node: no other instance
    /// can run it, so a drain keeps the run instead of handing it back.
    pub(crate) pinned_here: bool,
    /// Stops the run's steps at their next check: a cancel, or the claim
    /// found lost.
    pub(crate) cancel: CancelToken,
    /// The claim is gone (taken over, or the task deleted): nothing the run
    /// writes lands any more.
    lost: AtomicBool,
    /// No renewal was confirmed in time: the claim is no longer renewed, and
    /// is handed back once the database answers. The run isn't cancelled, so
    /// it writes no cancelled results; its writes stop landing once the claim
    /// is handed back or taken over.
    lapsed: AtomicBool,
    /// The run has begun its task: it moved it to processing, or finishes it
    /// as cancelled. A drain hands back the claims of runs that haven't.
    started: AtomicBool,
    /// When the last renewal known to have held the claim (or the claim's
    /// own write) was sent: on the database's clock the lease lasts at least
    /// the lease's length from then.
    confirmed: Mutex<Instant>,
}

/// A run's registration with its scheduler; dropping it (however the run
/// ends) unregisters it and gives back its places in the admission.
pub(crate) struct Registered {
    pub(super) shared: Arc<Shared>,
    pub(crate) lease: Arc<RunLease>,
}

impl RunLease {
    /// The claim `token` on `task_id`, whose write was sent at `claimed_at`;
    /// `pinned_here` when the task's input is staged on this node.
    pub(super) fn new(
        task_id: &str, token: String, claimed_at: Instant, pinned_here: bool,
    ) -> Self {
        Self {
            task_id: task_id.to_string(),
            token,
            pinned_here,
            cancel: CancelToken::new(),
            lost: AtomicBool::new(false),
            lapsed: AtomicBool::new(false),
            started: AtomicBool::new(false),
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

    pub(crate) fn started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    /// The run has begun its task.
    pub(super) fn start(&self) {
        self.started.store(true, Ordering::SeqCst);
    }

    /// Whether the claim is still renewed: neither lost nor lapsed.
    pub(crate) fn renewed(&self) -> bool {
        !self.lost() && !self.lapsed()
    }

    /// The claim is gone: the run stops at its next check. Whether it was
    /// held until now.
    pub(super) fn lose(&self) -> bool {
        let was_lost = self.lost.swap(true, Ordering::SeqCst);
        self.cancel.cancel();
        !was_lost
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

impl Drop for Registered {
    fn drop(&mut self) {
        let mut runs = self.shared.runs();
        let current = runs
            .get(&self.lease.task_id)
            .is_some_and(|lease| Arc::ptr_eq(lease, &self.lease));
        if current {
            runs.remove(&self.lease.task_id);
        }
        drop(runs);
        // A run dropped mid-way (its runtime shut down) never reached the
        // end that gives its places back; every other end gave them already.
        if current {
            self.shared.admission.release(&self.lease.task_id);
        }
        self.shared.ended.notify_waiters();
    }
}
