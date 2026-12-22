//! Handing claims back, so another instance may take their tasks at once,
//! and its claim counts no attempt.

use std::sync::Arc;

use apollo_storage::dto::Held;

use super::{RunLease, Scheduler};

impl Scheduler {
    /// Hands `lease`'s claim back once the database answers (at the next
    /// renewal), and gives back the run's places in the admission: its run
    /// is over here, or goes on only until the hand-back lands.
    pub(super) fn hand_back_later(&self, lease: &RunLease) {
        self.shared.admission.release(&lease.task_id);
        self.shared.hand_back().push(lease.held());
    }

    /// The claims waiting to be handed back.
    pub(crate) fn to_hand_back(&self) -> Vec<Held> {
        self.shared.hand_back().clone()
    }

    /// Hands back the claims waiting for it, waiting a renewal period at
    /// most; those not handed back wait for the next tick. A run still going
    /// on under a claim handed back stops: nothing it writes lands any more.
    pub(super) async fn hand_back(&self) {
        let pending = self.to_hand_back();
        if pending.is_empty() {
            return;
        }
        let limit = self.renew_every();
        match tokio::time::timeout(limit, self.shared.store.release_claims(&pending)).await {
            Ok(Ok(released)) => {
                self.connected(true);
                tracing::info!(claims = pending.len(), released, "handed task claims back");
                self.shared
                    .hand_back()
                    .retain(|held| !pending.contains(held));
                for held in &pending {
                    if let Some(run) = self.run_of(&held.task_id)
                        && run.token == held.token
                    {
                        run.lose();
                    }
                }
            }
            Ok(Err(e)) => {
                self.connected(false);
                tracing::warn!(error = %e, "could not hand task claims back");
            }
            Err(_) => {
                self.connected(false);
                tracing::warn!(after = ?limit, "handing task claims back timed out");
            }
        }
    }

    /// Stops every run and hands its claim back, with those waiting for it
    /// (a graceful stop): the tasks are claimable at once, and their next
    /// claim counts no attempt. Waits for a claim pass going on, so its
    /// claims are handed back too. The runs' places in the admission are
    /// given back. Returns how many claims were still held.
    ///
    /// The runs stop only once their claims are handed back: a run stopped
    /// before would write its steps as cancelled while its claim still
    /// holds, and a rerun would finish the task as cancelled. When the
    /// hand-back fails they are no longer renewed and their claims wait for
    /// the next hand-back, as when their renewals go unconfirmed.
    pub(crate) async fn hand_back_all(&self) -> u64 {
        let _pass = self.shared.takeover.pass.lock().await;
        self.hand_back_runs(&self.runs()).await
    }

    /// Stops `runs` and hands their claims back, with those waiting for it,
    /// as [`Scheduler::hand_back_all`] does for every run. The caller holds
    /// the pass lock.
    pub(super) async fn hand_back_runs(&self, runs: &[Arc<RunLease>]) -> u64 {
        let mut held: Vec<Held> = Vec::with_capacity(runs.len());
        for run in runs {
            self.shared.admission.release(&run.task_id);
            held.push(run.held());
        }
        for waiting in self.to_hand_back() {
            if !held.contains(&waiting) {
                held.push(waiting);
            }
        }
        if held.is_empty() {
            return 0;
        }
        match self.shared.store.release_claims(&held).await {
            Ok(released) => {
                self.connected(true);
                self.shared
                    .hand_back()
                    .retain(|waiting| !held.contains(waiting));
                // Nothing a run writes lands any more: no need to wait for it.
                for run in runs {
                    run.lose();
                }
                if released > 0 {
                    tracing::info!(tasks = released, "handed unfinished tasks back");
                }
                released
            }
            Err(e) => {
                self.connected(false);
                tracing::warn!(error = %e, "could not hand tasks back; handing them back once the database answers");
                let mut waiting = self.shared.hand_back();
                for run in runs {
                    run.lapse();
                    let claim = run.held();
                    if !waiting.contains(&claim) {
                        waiting.push(claim);
                    }
                }
                0
            }
        }
    }
}
