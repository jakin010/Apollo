//! Renewing the runs' claims, and stopping the renewal of runs whose
//! renewals aren't confirmed in time.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_storage::dto::{Held, Renewal};
use tokio::task::JoinHandle;

use super::{RunLease, Scheduler};

impl Scheduler {
    /// How often claims are renewed, and how long one renewal may take at
    /// most.
    pub(crate) fn renew_every(&self) -> Duration {
        self.shared.lease_ttl / 3
    }

    /// How long a run goes on renewing without a confirmed renewal: 5/6 of
    /// the lease. The last sixth is margin for the database's clock (a step,
    /// or skew between clustered SurrealDB nodes).
    pub(crate) fn unconfirmed_limit(&self) -> Duration {
        self.shared.lease_ttl * 5 / 6
    }

    /// Renews the claims every [`Scheduler::renew_every`] and hands back the
    /// claims waiting for it; with a shared database it also watches the
    /// runs' deadlines ([`Scheduler::unconfirmed_limit`]), however long a
    /// renewal takes. Runs until the returned task is aborted.
    pub(crate) fn spawn_renewal(&self) -> JoinHandle<()> {
        let renewals = self.clone();
        let deadlines = self.clone();
        tokio::spawn(async move {
            let renewals = async move {
                let mut tick = tokio::time::interval(renewals.renew_every());
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    tokio::join!(renewals.renew(), renewals.hand_back());
                }
            };
            let deadlines = async move {
                // On SQLite nobody takes a claim over, so an outage stops
                // nothing.
                if !deadlines.shared.store.shared() {
                    return;
                }
                loop {
                    let wait = deadlines.next_deadline().max(Duration::from_millis(1));
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        // A new run, whose deadline may come first.
                        () = deadlines.shared.registered.notified() => {}
                    }
                    deadlines.stop_unconfirmed();
                }
            };
            tokio::join!(renewals, deadlines);
        })
    }

    /// Renews the claims of the runs still renewed, waiting a renewal period
    /// at most, and acts on what it found: a claim held by a task finished or
    /// cancelled elsewhere cancels its run; a claim lost stops its run, whose
    /// writes no longer land, and gives back its places in the admission.
    pub(crate) async fn renew(&self) {
        let runs: Vec<Arc<RunLease>> = self.runs().into_iter().filter(|r| r.renewed()).collect();
        if runs.is_empty() {
            return;
        }
        let held: Vec<Held> = runs.iter().map(|r| r.held()).collect();
        let sent = Instant::now();
        let limit = self.renew_every();
        let renewal = self.shared.store.renew_claims(&held, self.shared.lease_ttl);
        let renewals = match tokio::time::timeout(limit, renewal).await {
            Ok(Ok(renewals)) => renewals,
            // Out of touch with the database: the runs go on until their
            // deadline, and the next tick tries again.
            Ok(Err(e)) => {
                self.connected(false);
                tracing::warn!(error = %e, "could not renew task leases");
                return;
            }
            Err(_) => {
                self.connected(false);
                tracing::warn!(after = ?limit, "renewing task leases timed out");
                return;
            }
        };
        self.connected(true);
        for (run, renewal) in runs.iter().zip(renewals) {
            match renewal {
                Renewal::Held(state) => {
                    run.confirm(sent);
                    if state.is_terminal() && !run.cancel.is_cancelled() {
                        tracing::info!(task = %run.task_id, state = state.as_str(), "task finished or cancelled elsewhere; stopping it");
                        run.cancel.cancel();
                    }
                }
                Renewal::Unknown => {}
                Renewal::Lost => {
                    if run.lose() {
                        tracing::warn!(task = %run.task_id, "lost the task's lease (another instance took it over, or it was deleted); stopping it");
                        self.shared.admission.release(&run.task_id);
                    }
                }
            }
        }
    }

    /// How long until the earliest deadline of a run still renewed (see
    /// [`Scheduler::unconfirmed_limit`]); a renewal period when there is
    /// none.
    pub(crate) fn next_deadline(&self) -> Duration {
        let limit = self.unconfirmed_limit();
        self.runs()
            .iter()
            .filter(|r| r.renewed())
            .map(|r| limit.saturating_sub(r.confirmed().elapsed()))
            .min()
            .unwrap_or_else(|| self.renew_every())
    }

    /// Stops renewing the claims with no renewal confirmed for most of the
    /// lease: past this, their lease may lapse on the database's clock and
    /// another instance take the task over. Their claims are handed back once
    /// the database answers.
    fn stop_unconfirmed(&self) {
        let limit = self.unconfirmed_limit();
        for run in self.runs() {
            let unconfirmed = run.confirmed().elapsed();
            if !run.renewed() || unconfirmed < limit {
                continue;
            }
            if run.lapse() {
                tracing::warn!(task = %run.task_id, ?unconfirmed, "no lease renewal confirmed for most of the lease; handing the task back once the database answers");
                self.hand_back_later(&run);
            }
        }
    }
}
