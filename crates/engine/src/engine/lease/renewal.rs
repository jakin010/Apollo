//! Renewing the runs' claims, and stopping the runs whose renewal isn't
//! confirmed in time.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use apollo_storage::{Held, Renewal};

use super::RunCtl;
use crate::Engine;

impl Engine {
    /// The claim `run` holds, renewed now: whether it still holds it, and the
    /// task's state. On a shared database it waits a renewal period at most.
    pub(crate) async fn renew_one(&self, run: &RunCtl) -> Renewal {
        let held = [run.held()];
        let sent = Instant::now();
        let renewal = self.inner.storage.renew_claims(&held, self.inner.lease_ttl);
        let renewed = if self.inner.storage.shared() {
            match tokio::time::timeout(self.renew_every(), renewal).await {
                Ok(r) => r,
                Err(_) => return Renewal::Unknown,
            }
        } else {
            renewal.await
        };
        let renewal = match renewed {
            Ok(r) => r.first().copied().unwrap_or(Renewal::Unknown),
            Err(e) => {
                tracing::warn!(error = %e, "could not renew a task's claim");
                Renewal::Unknown
            }
        };
        if let Renewal::Held(_) = renewal {
            run.confirm(sent);
        }
        renewal
    }

    /// How often claims are renewed, and how long one renewal may take at most.
    pub(crate) fn renew_every(&self) -> Duration {
        self.inner.lease_ttl / 3
    }

    /// How long a run goes on without a confirmed renewal: 5/6 of the lease.
    /// The last sixth is margin for the database's clock (a step, or skew
    /// between clustered SurrealDB nodes).
    pub(crate) fn unconfirmed_limit(&self) -> Duration {
        self.inner.lease_ttl * 5 / 6
    }

    /// How long until the earliest deadline of a run still going (see
    /// [`Engine::unconfirmed_limit`]); a renewal period when none is.
    pub(crate) fn next_deadline(&self) -> Duration {
        self.runs()
            .iter()
            .filter(|r| !r.lost())
            .map(|r| {
                self.unconfirmed_limit()
                    .saturating_sub(r.confirmed().elapsed())
            })
            .min()
            .unwrap_or_else(|| self.renew_every())
    }

    /// Start watching the runs' deadlines (with a shared database): each run
    /// is stopped once no renewal has been confirmed for
    /// [`Engine::unconfirmed_limit`], however long a renewal takes.
    pub(crate) fn spawn_deadlines(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            loop {
                let wait = engine.next_deadline().max(Duration::from_millis(1));
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    // A new run, whose deadline may come first.
                    _ = engine.inner.registered.notified() => {}
                }
                engine.stop_unconfirmed(&engine.runs());
            }
        });
    }

    /// Start renewing this process's claims (its tasks' and its webhook
    /// deliveries') every third of the lease (with a shared database; on
    /// SQLite nobody takes a claim over). It goes on while the engine stops,
    /// until its claims are handed back.
    pub(crate) fn spawn_renewal(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(engine.renew_every());
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                tokio::join!(engine.renew_runs(), engine.renew_deliveries());
            }
        });
    }

    /// Renew the claims of the runs still going, and hand back those of runs
    /// stopped because no renewal was confirmed in time.
    async fn renew_runs(&self) {
        let live: Vec<Arc<RunCtl>> = self.runs().into_iter().filter(|r| !r.lost()).collect();
        let pending = self
            .inner
            .unreleased
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        tokio::join!(self.renew_live(&live), self.release_unreleased(pending));
    }

    /// Renew `runs`' claims, waiting a renewal period at most, and act on what
    /// the renewal found. (Runs whose renewals aren't confirmed in time are
    /// stopped by [`Engine::spawn_deadlines`].)
    async fn renew_live(&self, runs: &[Arc<RunCtl>]) {
        // No round trip, so nothing to tell about the connection.
        if runs.is_empty() {
            return;
        }
        let held: Vec<Held> = runs.iter().map(|r| r.held()).collect();
        let sent = Instant::now();
        let limit = self.renew_every();
        let renewal = self.inner.storage.renew_claims(&held, self.inner.lease_ttl);
        match tokio::time::timeout(limit, renewal).await {
            Ok(Ok(renewals)) => {
                self.connected(true);
                for (run, renewal) in runs.iter().zip(renewals) {
                    match renewal {
                        Renewal::Held(state) => {
                            run.confirm(sent);
                            // Finished or cancelled elsewhere (a cancel through
                            // another instance, say): the items stop and finish
                            // as cancelled.
                            if state.is_terminal() && !run.cancel.swap(true, Ordering::SeqCst) {
                                tracing::info!(task = %run.task_id, state = state.as_str(), "task finished elsewhere; stopping it");
                                self.inner.cancelled.notify_waiters();
                            }
                        }
                        Renewal::Unknown => {}
                        Renewal::Lost => {
                            if !run.lost() {
                                tracing::warn!(task = %run.task_id, "lost the task's lease (another instance took it over); stopping it");
                                self.lose(run);
                            }
                        }
                    }
                }
            }
            // Out of touch with the database: the runs go on until their
            // deadline, and the next tick tries again.
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not renew task leases");
                self.connected(false);
            }
            Err(_) => {
                tracing::warn!(after = ?limit, "renewing task leases timed out");
                self.connected(false);
            }
        }
    }

    /// Stop the runs with no renewal confirmed for most of the lease: past
    /// this, their lease may lapse on the database's clock and another
    /// instance take the task over. Their claims are handed back later.
    fn stop_unconfirmed(&self, runs: &[Arc<RunCtl>]) {
        for run in runs {
            let unconfirmed = run.confirmed().elapsed();
            if run.lost() || unconfirmed < self.unconfirmed_limit() {
                continue;
            }
            tracing::warn!(task = %run.task_id, ?unconfirmed, "no lease renewal confirmed for most of the lease; stopping the task, to hand it back once the database answers");
            self.lose(run);
            self.inner
                .unreleased
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(run.held());
        }
    }
}
