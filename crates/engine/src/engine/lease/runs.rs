//! The runs this process has registered, and the claims their writes are
//! fenced by.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use apollo_storage::{Fence, Lease};

use super::{RunCtl, Running};
use crate::Engine;

impl Engine {
    /// The lease for a claim with `token`.
    pub(crate) fn lease<'a>(&'a self, token: &'a str) -> Lease<'a> {
        Lease {
            token,
            node: &self.inner.node,
            process: &self.inner.process,
            ttl: self.inner.lease_ttl,
        }
    }

    /// This instance's node id.
    pub fn node(&self) -> &str {
        &self.inner.node
    }

    /// The fence for this handle's writes: its run's claim, if it is a run's.
    pub(crate) fn fence(&self) -> Fence<'_> {
        match &self.run {
            Some(run) => Fence::Claim(&run.token),
            None => Fence::Unchecked,
        }
    }

    /// Whether this handle's run has lost its claim (it writes nothing more).
    pub(crate) fn lost(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.lost())
    }

    /// Register a run of `task_id` with claim `token`, whose write was sent at
    /// `claimed_at`. `None` once the engine is shutting down.
    pub(crate) fn register(
        &self, task_id: &str, token: String, claimed_at: Instant,
    ) -> Option<Running> {
        let ctl = Arc::new(RunCtl {
            task_id: task_id.to_string(),
            token,
            cancel: Arc::new(AtomicBool::new(false)),
            lost: AtomicBool::new(false),
            confirmed: std::sync::Mutex::new(claimed_at),
        });
        let old = {
            // Checked under the lock the shutdown's snapshot takes: a run is
            // either in that snapshot, or refused.
            let mut runs = self
                .inner
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.closing.load(Ordering::SeqCst) {
                return None;
            }
            runs.insert(task_id.to_string(), ctl.clone())
        };
        // Its deadline may be the earliest (a slow claim write).
        self.inner.registered.notify_one();
        // Claims leave out tasks this process runs, so there's no earlier run;
        // if there were, it would be fenced out anyway: stop it.
        if let Some(old) = old {
            self.lose(&old);
        }
        Some(Running {
            inner: Arc::clone(&self.inner),
            ctl,
        })
    }

    /// The handle a run's work goes through: pinned to the current config,
    /// and fenced by the run's claim.
    pub(crate) fn running(&self, run: &Running) -> Engine {
        let mut handle = self.pinned();
        handle.run = Some(Arc::clone(&run.ctl));
        handle
    }

    /// The run lost its claim: it writes nothing more, and its items stop at
    /// their next checkpoint.
    pub(super) fn lose(&self, ctl: &RunCtl) {
        ctl.lost.store(true, Ordering::SeqCst);
        ctl.cancel.store(true, Ordering::SeqCst);
        self.inner.cancelled.notify_waiters();
    }

    /// Stop this process's run of `task_id`, if there is one, as a run whose
    /// claim is gone (its task was deleted): its items stop at their next
    /// checkpoint, and it writes nothing more.
    pub(crate) fn stop_run(&self, task_id: &str) {
        let run = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(task_id)
            .cloned();
        if let Some(run) = run
            && !run.lost()
        {
            self.lose(&run);
        }
    }

    pub(super) fn runs(&self) -> Vec<Arc<RunCtl>> {
        self.inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }
}
