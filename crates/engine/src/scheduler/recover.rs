//! Startup recovery: resuming the tasks a stop or crash left, and sending
//! the FINISHED events it stranded.

use crate::error::EngineError;
use crate::lifecycle::Phase;
use crate::webhook::OutboxDelivery;

use super::Scheduler;

/// Renewal periods recovery's redelivery waits at most for this node to
/// settle; after that the periodic redelivery (or the next start) sends the
/// events whose claims lapsed.
const UNSETTLED_TICKS: u32 = 30;

impl Scheduler {
    /// Startup recovery, run once before serving:
    /// 1. sends the FINISHED events a crash stranded between the finish and
    ///    its delivery: on a shared database those nobody is delivering, and
    ///    from one lease on (settled by then) also those whose claim lapsed,
    ///    so a crash's events are sent even with `redelivery_secs = 0`;
    /// 2. resumes the unfinished tasks this node may take ([`Scheduler::claim_pass`]):
    ///    on a database only this process uses (SQLite) every one, as resumed
    ///    whatever the limits; on a shared one those nobody holds;
    /// 3. from then on looks again every third of the lease
    ///    ([`Scheduler::spawn_takeover`]): for the tasks nobody holds, such as
    ///    one whose run gave its claim up, and on a shared database also for
    ///    those whose holder stopped renewing its lease.
    ///
    /// A claim never handed back counts a resume attempt; one handed back, by
    /// a stop or by its run, counts none.
    ///
    /// A node that drains before its recovery takes nothing, so the next
    /// taker counts the crash's attempt. Returns how many tasks were resumed.
    ///
    /// It runs in a task of its own, so a caller that stops waiting (a stop
    /// during startup drops this call) cuts no claim short: recovery goes on
    /// to its next safe point, as a claim pass does at a drain, and the
    /// stop's hand-back waits for it.
    pub(crate) async fn recover(&self) -> Result<usize, EngineError> {
        let scheduler = self.clone();
        tokio::spawn(async move { scheduler.recover_here().await })
            .await
            .map_err(|e| EngineError::Join(format!("recovering tasks: {e}")))?
    }

    async fn recover_here(&self) -> Result<usize, EngineError> {
        if let Some(outbox) = &self.outbox {
            self.redeliver_stranded(outbox).await;
        }
        let resumed = self.claim_pass().await?;
        self.keep_loop(self.spawn_takeover());
        Ok(resumed.len())
    }

    /// Sends the pending FINISHED events this node may claim now, and on a
    /// shared database, once it is settled, those whose claim lapsed, round
    /// after round until none is left (a round takes a bounded batch).
    async fn redeliver_stranded(&self, outbox: &OutboxDelivery) {
        drop(outbox.round().await);
        if !self.shared.store.shared() {
            return;
        }
        let scheduler = self.clone();
        let outbox = outbox.clone();
        let redelivery = tokio::spawn(async move {
            let mut tick = tokio::time::interval(scheduler.renew_every());
            tick.tick().await;
            let mut unsettled = 0;
            loop {
                tick.tick().await;
                if scheduler.closing() {
                    return;
                }
                // Drained by hand: wait for the undrain. A stop still ends it
                // below.
                let lifecycle = &scheduler.lifecycle;
                let drained_by_hand = || lifecycle.drained() && lifecycle.phase() < Phase::Draining;
                if drained_by_hand() {
                    continue;
                }
                if !scheduler.settled() {
                    unsettled += 1;
                    if unsettled > UNSETTLED_TICKS {
                        return;
                    }
                    continue;
                }
                if !outbox.round().await.more {
                    // Drained by hand meanwhile: not done, so wait for the
                    // undrain.
                    if drained_by_hand() {
                        continue;
                    }
                    return;
                }
            }
        });
        self.keep_loop(redelivery);
    }
}
