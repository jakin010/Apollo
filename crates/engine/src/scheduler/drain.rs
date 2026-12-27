//! Draining and stopping: when this main takes no more work, waiting for its
//! runs, and giving back their tasks within a limit.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::Scheduler;
use crate::admission::Admission;
use crate::lifecycle::Phase;

/// The wait before a stop tries again to give back what the database refused.
const GIVE_BACK_AFTER: Duration = Duration::from_millis(100);

/// How long a stop waits for claims whose store got no answer and that may
/// still land: most of [`HAND_BACK_LIMIT`](crate::HAND_BACK_LIMIT).
const AWAIT_STORES: Duration = Duration::from_secs(4);

/// The wait between two tries to give such a claim back.
const LAND_AFTER: Duration = Duration::from_millis(500);

impl Scheduler {
    /// Whether this main may hold a task more now: not while it drains, is
    /// drained by hand or stops, nor while memory is over its limit.
    pub(super) fn may_take_work(&self) -> bool {
        !self.closing()
            && self.lifecycle.taking_work()
            && Admission::check_memory(&self.live()).is_ok()
    }

    /// Returns once this main takes no work any more, at once if so. Not while
    /// it is drained by hand: that ends.
    pub(super) async fn until_no_more_work(&self) {
        tokio::select! {
            () = self.lifecycle.reached(Phase::Draining) => {}
            () = self.until_closing() => {}
        }
    }

    /// Whether the scheduler is stopping: its claims are being given back.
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

    pub(super) fn close(&self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.claims.close();
        self.shared.closed.notify_waiters();
    }

    /// Returns once the line has ended, at once when none was started. By then
    /// each claim it wrote has a run or was given back.
    async fn until_line_ends(&self) {
        drop(self.shared.line_goes_on.lock().await);
    }

    /// Returns once no submission is storing a task with a claim. By then each
    /// such claim has a run or is to be given back. Call it after
    /// [`Scheduler::close`]: from then on none begins.
    async fn until_stored(&self) {
        drop(self.shared.storing.write().await);
    }

    /// Gives back every claim, tried again until the database took them all. One
    /// whose store got no answer is tried again until `stores_until`, as it may
    /// still land. Returns how many were still held.
    async fn give_back_all(&self, stores_until: Instant) -> usize {
        let claims = &self.shared.claims;
        let mut tasks = 0;
        loop {
            let wait = match claims.give_back_all().await {
                None => GIVE_BACK_AFTER,
                Some(given_back) => {
                    tasks += given_back;
                    if !claims.may_still_land() || Instant::now() + LAND_AFTER > stores_until {
                        return tasks;
                    }
                    LAND_AFTER
                }
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// A stop's drain, once the lifecycle drains: the line ends, and with it
    /// all taking of work, then the runs are waited for. Work that waits holds
    /// no claim, so there is nothing to give back for it: another main may take
    /// it, or this one after its restart. All of it takes `wait` at most
    /// (`None`: as long as it takes), and a forced stop cuts it short. Returns
    /// whether every run ended.
    ///
    /// The tasks of the runs still going on are given back by the stop's
    /// [`Scheduler::hand_back_within`].
    pub(crate) async fn drain(&self, wait: Option<Duration>) -> bool {
        let drained = async {
            self.until_line_ends().await;
            self.shared.claims.until_none().await;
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

    /// A stop's hand-back: from now on nothing is taken and a task submitted is
    /// given back at once; then every task that runs here is given back and its
    /// run stops, so a clean restart counts no crash and another main may take
    /// the tasks at once. The row in `nodes` is marked as stopped after the last
    /// one. Gives up after `limit` ([`HAND_BACK_LIMIT`](crate::HAND_BACK_LIMIT)
    /// for a stop): the claims not given back then run out, which counts a crash
    /// of each task that stored nothing. Returns whether it finished.
    pub(crate) async fn hand_back_within(&self, limit: Duration) -> bool {
        self.close();
        let stores_until = Instant::now() + AWAIT_STORES;
        let handed_back = async {
            // The runs don't wait for the line, which may still wait for a take
            // that got no answer.
            let (mut tasks, (), ()) = tokio::join!(
                self.give_back_all(stores_until),
                self.until_line_ends(),
                self.until_stored(),
            );
            // What came from the line or a submission meanwhile.
            tasks += self.give_back_all(stores_until).await;
            if tasks > 0 {
                tracing::info!(tasks, "gave the unfinished tasks back");
            }
            if let Some(node) = self.shared.own_node.get() {
                node.stop().await;
            }
        };
        if tokio::time::timeout(limit, handed_back).await.is_ok() {
            return true;
        }
        tracing::warn!(
            after = ?limit,
            lease = ?self.shared.lease_ttl,
            "could not give the tasks back in time; their claims run out after the lease, and that counts as a crash of each task that stored nothing"
        );
        false
    }
}
