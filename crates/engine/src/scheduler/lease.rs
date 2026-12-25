use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use apollo_domain::cancel::CancelToken;
use apollo_domain::task::Task;
use apollo_storage::{Fence, Held};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::scheduler::Shared;
use crate::runner::RunEnd;

/// Why a run was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopCause {
    /// The task was cancelled, or finished elsewhere.
    Cancelled,
    /// The task's deadline passed.
    Expired,
    /// The claim is gone.
    Lost,
}

/// One run of a task by this node, under its claim.
pub(crate) struct RunLease {
    pub(crate) task_id: String,
    /// The claim: fences the run's writes.
    pub(crate) token: String,
    /// The task's input is local to this node (an upload or a local file): no
    /// other instance can run it, so a drain keeps the run instead of handing
    /// it back.
    pub(crate) pinned_here: bool,
    /// Stops the run's steps at their next check. Only [`RunLease::stop`]
    /// fires it.
    pub(crate) cancel: CancelToken,
    /// Why the run was stopped first; `None` while it wasn't.
    stop_cause: watch::Sender<Option<StopCause>>,
    /// The claim is gone (taken over, or the task deleted): nothing the run
    /// writes lands any more.
    lost: AtomicBool,
    /// No renewal was confirmed in time: the claim is no longer renewed, and
    /// is handed back once the database answers. The run isn't cancelled, so
    /// it writes no cancelled results; its writes stop landing once the claim
    /// is handed back or taken over.
    lapsed: AtomicBool,
    /// The run has begun its task: it moved it to processing, or finishes it
    /// without running it. A drain hands back the claims of runs that haven't.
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
    /// Stops the run once its task's deadline passes; ends with the
    /// registration. `None` without a deadline.
    pub(super) deadline_timer: Option<JoinHandle<()>>,
}

impl RunLease {
    /// The claim `token` on `task_id`, whose write was sent at `claimed_at`;
    /// `pinned_here` when the task's input is local to this node.
    pub(super) fn new(
        task_id: &str, token: String, claimed_at: Instant, pinned_here: bool,
    ) -> Self {
        Self {
            task_id: task_id.to_string(),
            token,
            pinned_here,
            cancel: CancelToken::new(),
            stop_cause: watch::Sender::new(None),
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

    /// Stops the run for `cause`: its steps at their next check, its waits on
    /// [`RunLease::stopped`] at once. The first cause stays; whether this was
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

    /// Why the run was stopped first; `None` while it wasn't.
    pub(crate) fn stop_cause(&self) -> Option<StopCause> {
        *self.stop_cause.borrow()
    }

    /// Ends once the run was stopped, at once if it was already.
    pub(crate) async fn stopped(&self) {
        let mut cause = self.stop_cause.subscribe();
        // An error means the sender is gone, and `self` holds it.
        let _ = cause.wait_for(Option::is_some).await;
    }

    /// What the run of `task`, which came to `end`, ends as: a run whose
    /// claim is gone has nothing to finish, and one stopped by its deadline
    /// fails with the deadline's error, whatever it came to.
    pub(super) fn end(&self, task: &Task, end: RunEnd) -> RunEnd {
        if self.lost() || end == RunEnd::Lost {
            RunEnd::Lost
        } else if self.stop_cause() == Some(StopCause::Expired) {
            RunEnd::Expired(task.deadline_error())
        } else {
            end
        }
    }

    /// The claim is gone: the run stops at its next check. Whether it was
    /// held until now.
    pub(super) fn lose(&self) -> bool {
        let was_lost = self.lost.swap(true, Ordering::SeqCst);
        self.stop(StopCause::Lost);
        !was_lost
    }

    /// The task's deadline passed: the run stops, and fails its task unless
    /// it was stopped before.
    fn expire(&self) {
        if self.stop(StopCause::Expired) {
            tracing::info!(task = %self.task_id, "the task's deadline passed; stopping it");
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

impl Registered {
    /// Stops the run once `left`, the time until its task's deadline, has
    /// gone by, whatever the run is doing; at once when none is left. Call it
    /// once the claim's write has answered: `left` was read on the database's
    /// clock before that, so the run never stops before the deadline.
    pub(super) fn arm_deadline(&mut self, left: Duration) {
        if left.is_zero() {
            self.lease.expire();
            return;
        }
        let lease = Arc::clone(&self.lease);
        self.deadline_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(left).await;
            lease.expire();
        }));
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        if let Some(timer) = &self.deadline_timer {
            timer.abort();
        }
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
