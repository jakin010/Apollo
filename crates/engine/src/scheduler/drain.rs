//! Draining for a stop: which work a node still takes over while it drains,
//! handing back the claims of runs that haven't begun, waiting for those
//! that have, and the stop's hand-back of the rest within a limit.

use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_storage::ClaimMode;
use apollo_storage::dto::{ClaimQuery, Held};
use tokio::task::JoinHandle;

use super::Scheduler;
use crate::lifecycle::Phase;

/// Which tasks a claim pass may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    /// Any this node may run.
    All,
    /// Only those whose input is local to this node, while it is drained by
    /// hand: nobody else can run them, and they were admitted here already.
    Pinned,
}

impl Scheduler {
    /// Which tasks a claim pass may take now: any while this node takes work
    /// over, its own pinned ones while it is drained by hand, none once it
    /// drains for a stop or stops.
    pub(super) fn scope(&self) -> Option<Scope> {
        let lifecycle = &self.lifecycle;
        if self.closing() {
            None
        } else if lifecycle.taking_work() {
            Some(Scope::All)
        } else if lifecycle.phase() < Phase::Draining {
            Some(Scope::Pinned)
        } else {
            None
        }
    }

    /// Whether a pass of `scope` may still take work.
    pub(super) fn taking(&self, scope: Scope) -> bool {
        let lifecycle = &self.lifecycle;
        !self.closing()
            && match scope {
                Scope::All => lifecycle.taking_work(),
                Scope::Pinned => lifecycle.phase() < Phase::Draining,
            }
    }

    /// Returns once a pass of `scope` may take no more work (at once if so).
    pub(super) async fn until_not_taking(&self, scope: Scope) {
        let lifecycle = &self.lifecycle;
        let stop = async {
            match scope {
                Scope::All => lifecycle.until_not_taking_work().await,
                Scope::Pinned => lifecycle.reached(Phase::Draining).await,
            }
        };
        tokio::select! {
            () = stop => {}
            () = self.until_closing() => {}
        }
    }

    /// Whether the scheduler is stopping: its claims are being handed back.
    pub(crate) fn closing(&self) -> bool {
        self.shared.closing.load(Ordering::SeqCst)
    }

    /// Returns once the scheduler is stopping (at once if it is).
    async fn until_closing(&self) {
        let closed = self.shared.closed.notified();
        tokio::pin!(closed);
        // Registered before the check, so a wake in between isn't missed.
        closed.as_mut().enable();
        if self.closing() {
            return;
        }
        closed.await;
    }

    /// Reads the database as a claim pass would, waiting a lease at most,
    /// and claims nothing: only to note whether it answers, so the contact
    /// this node reports stays current while it takes no work over.
    pub(super) async fn keep_in_touch(&self) {
        // The read notes the contact itself; its answer isn't needed.
        let query = ClaimQuery::new(ClaimMode::Open, &self.shared.node, self.pin_grace(), 1);
        let _ = self.candidates(&query).await;
    }

    /// A stop's drain, once the lifecycle drains (its claim passes take
    /// nothing from then on): on a shared database it hands back at once the
    /// claims of the runs that haven't begun their task, unless its input is
    /// local to this node, and those waiting to be handed back, so another
    /// instance may take them; then it waits for the runs to end. A task
    /// pinned here, and every task on a database only this process uses,
    /// nobody else could take: its run is kept and waited for. Only a judge's
    /// run that waits for its subject secret hands its own claim back, on
    /// every database. Tasks submitted meanwhile still run, and are waited
    /// for. All of it takes `wait` at most (`None`: as long as it takes), and
    /// a forced stop cuts it short. Returns whether every run ended.
    ///
    /// The runs still going on are handed back by the stop's
    /// [`Scheduler::hand_back_within`], which also hands back what this one
    /// could not.
    pub(crate) async fn drain(&self, wait: Option<Duration>) -> bool {
        let drained = async {
            if self.shared.store.shared() {
                self.hand_back_unstarted().await;
            }
            self.until_runs_end().await;
        };
        let ended = async {
            match wait {
                None => {
                    drained.await;
                    true
                }
                Some(wait) => tokio::time::timeout(wait, drained).await.is_ok(),
            }
        };
        tokio::select! {
            ended = ended => ended,
            () = self.lifecycle.until_forced() => false,
        }
    }

    /// Hands back the claims of the runs that haven't begun their task and
    /// that another instance could take (their input isn't local to this
    /// node), and those waiting for it.
    async fn hand_back_unstarted(&self) {
        // A claim pass going on ends at the drain; its runs are among these
        // if they haven't begun.
        let _pass = self.shared.takeover.pass.lock().await;
        let unstarted: Vec<_> = self
            .runs()
            .into_iter()
            .filter(|run| run.renewed() && !run.started() && !run.pinned_here)
            .collect();
        let released = self.hand_back_runs(&unstarted).await;
        if released > 0 {
            tracing::info!(
                tasks = released,
                "draining: handed back the tasks not started yet"
            );
        }
    }

    /// Returns once no run goes on here.
    async fn until_runs_end(&self) {
        loop {
            let ended = self.shared.ended.notified();
            tokio::pin!(ended);
            // Registered before the check, so an end in between isn't missed.
            ended.as_mut().enable();
            if self.runs().is_empty() {
                return;
            }
            ended.await;
        }
    }

    /// A stop's hand-back: from now on no claim pass runs and a task
    /// submitted is handed back at once; then every run stops and its claim
    /// is handed back, with those waiting for it (see
    /// [`Scheduler::hand_back_all`]), so a clean restart counts no attempt
    /// and another instance may take the tasks at once. Gives up after
    /// `limit` ([`HAND_BACK_LIMIT`](crate::HAND_BACK_LIMIT) for a stop):
    /// the claims not handed back then lapse after the lease, and each counts
    /// an attempt when it is taken over. Returns whether it finished.
    pub(crate) async fn hand_back_within(&self, limit: Duration) -> bool {
        self.shared.closing.store(true, Ordering::SeqCst);
        // A claim pass going on ends at its next step, and is waited out by
        // the hand-back, so nothing is claimed after it.
        self.shared.closed.notify_waiters();
        if tokio::time::timeout(limit, self.hand_back_all())
            .await
            .is_ok()
        {
            return true;
        }
        tracing::warn!(
            after = ?limit,
            lease = ?self.shared.lease_ttl,
            "could not hand the tasks back in time; their claims lapse after the lease, and each counts a resume attempt when it is taken over"
        );
        false
    }

    /// Hands `held`, a claim that has no run here, back at once, and gives
    /// back the task's places in the admission.
    pub(super) fn hand_back_now(&self, held: Held) -> JoinHandle<()> {
        self.shared.admission.release(&held.task_id);
        let scheduler = self.clone();
        tokio::spawn(async move {
            match scheduler
                .shared
                .store
                .release_claims(std::slice::from_ref(&held))
                .await
            {
                Ok(_) => scheduler.connected(true),
                Err(e) => {
                    scheduler.connected(false);
                    tracing::warn!(error = %e, "could not hand a task back as the scheduler stops; handing it back once the database answers");
                    scheduler.shared.hand_back().push(held);
                }
            }
        })
    }
}
