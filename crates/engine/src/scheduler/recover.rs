//! What a main does at its start before it serves, and the loops it runs from
//! then on.

use std::sync::Arc;

use apollo_domain::place::Place;
use apollo_storage::dto::{FreeEnd, Freed, HeldClaim};

use super::Scheduler;
use super::line::Line;
use crate::error::EngineError;
use crate::lifecycle::Phase;
use crate::maintenance::{CleanUp, CleanUpRuns, EndCause, OwnNode};
use crate::runner::RunEnd;
use crate::webhook::OutboxDelivery;

/// Renewal periods recovery's redelivery waits at most for this node to
/// settle; after that the periodic redelivery (or the next start) sends the
/// events whose claims lapsed.
const UNSETTLED_TICKS: u32 = 30;

impl Scheduler {
    /// The start, run once before serving:
    /// 1. writes this main's row in `nodes`, before it takes anything. A database
    ///    that a newer Apollo updated meanwhile fails the start;
    /// 2. sends the FINISHED events a crash stranded between the finish and
    ///    its delivery: on a shared database those nobody is delivering, and
    ///    from one lease on (settled by then) also those whose claim lapsed,
    ///    so a crash's events are sent even with `redelivery_secs = 0`;
    /// 3. on a database only this process uses, frees what mains held: their
    ///    process is dead. That counts a crash of each task that had stored
    ///    nothing. On a shared one every claim waits for its lapse;
    /// 4. begins to take work and to clean up, both also on SQLite: nobody else
    ///    would.
    ///
    /// Returns how many tasks it freed. It runs in a task of its own, so a
    /// caller that stops waiting (a stop during startup drops this call) cuts
    /// nothing short.
    pub(crate) async fn recover(&self) -> Result<usize, EngineError> {
        let scheduler = self.clone();
        tokio::spawn(async move { scheduler.recover_here().await })
            .await
            .map_err(|e| EngineError::Join(format!("recovering tasks: {e}")))?
    }

    async fn recover_here(&self) -> Result<usize, EngineError> {
        // Kept before its first write, so that a stop finds it.
        let node = self.shared.own_node.get_or_init(|| self.own_node());
        node.start().await?;
        self.keep_loop(node.spawn());
        if let Some(outbox) = &self.outbox {
            self.redeliver_stranded(outbox).await;
        }
        let freed = if self.shared.store.several_mains() {
            0
        } else {
            self.free_what_mains_held().await?
        };
        // So that new work goes behind what waits already. Logged there.
        let _ = self.shared.line_counts.refresh().await;
        self.take_work();
        self.clean_up_from_now();
        Ok(freed)
    }

    fn own_node(&self) -> Arc<OwnNode> {
        let shared = &self.shared;
        Arc::new(OwnNode::new(
            Arc::clone(&shared.store),
            self.contact(),
            self.live_cell(),
            &shared.node,
            &shared.process,
            shared.claims.renew_every(),
        ))
    }

    fn clean_up_from_now(&self) {
        let shared = &self.shared;
        let clean_up = CleanUp::new(
            Arc::clone(&shared.store),
            Arc::new(self.clone()),
            self.contact(),
            &shared.node,
            &shared.process,
            shared.lease_ttl,
        );
        self.keep_loop(clean_up.spawn());
    }

    /// Counts what waits and takes work for each free slot from now on, until
    /// it drains or stops. Without it only new work runs, when a slot is free.
    pub(crate) fn take_work(&self) {
        self.keep_loop(self.shared.line_counts.spawn());
        self.start_line();
        self.watch_secret();
    }

    /// Starts the one line of this main. It isn't one of the loops that are
    /// aborted: it ends once no more work is taken.
    fn start_line(&self) {
        let shared = &self.shared;
        let Ok(goes_on) = Arc::clone(&shared.line_goes_on).try_lock_owned() else {
            return;
        };
        let line = Line::new(
            Arc::clone(&shared.store),
            Arc::new(self.clone()),
            self.run_slots.clone(),
            &shared.node,
            &shared.process,
            shared.lease_ttl,
        );
        if shared.line.set(line.waker()).is_err() {
            return;
        }
        tokio::spawn(async move {
            line.run().await;
            drop(goes_on);
        });
    }

    /// Lets the line look at waiting judge tasks again each time the database
    /// begins to accept this main's subject secret.
    fn watch_secret(&self) {
        let Some(secret) = self.judge_secret.clone() else {
            return;
        };
        let scheduler = self.clone();
        self.keep_loop(tokio::spawn(async move {
            loop {
                secret.until_accepted().await;
                scheduler.can_run_more();
                secret.until_refused().await;
            }
        }));
    }

    /// Frees every task a main held and ends those that crashed for the third
    /// time (as cancelled when a cancel was stored), then ties each task whose
    /// input is on this machine to this main: a main that had another name left
    /// them.
    async fn free_what_mains_held(&self) -> Result<usize, EngineError> {
        let store = &self.shared.store;
        let mut freed = 0;
        for claim in store.held_by_mains().await? {
            match self.free_dropped(&claim).await {
                Ok(was_freed) => freed += usize::from(was_freed),
                // Its claim runs out, and the clean-up frees it then.
                Err(error) => {
                    tracing::warn!(task = %claim.task_id, %error, "could not free a task that an earlier process held");
                }
            }
        }
        let tied = store.retie_all(&self.shared.node).await?;
        if tied > 0 {
            tracing::info!(
                tasks = tied,
                "took over the uploads that were tied to an earlier name of this main"
            );
        }
        Ok(freed)
    }

    async fn free_dropped(&self, claim: &HeldClaim) -> Result<bool, EngineError> {
        let store = &self.shared.store;
        let freed = Freed::dropped(claim.place.clone());
        match store.free(&claim.task_id, &claim.token, &freed).await? {
            FreeEnd::Freed => Ok(true),
            FreeEnd::ThirdCrash => {
                if let Some(task) = store.get_task(&claim.task_id).await? {
                    let end = RunEnd::Unrunnable(Self::crashes_error());
                    let place: &Place = &claim.place;
                    self.end(&task, &claim.token, end, place, EndCause::Crashes)
                        .await?;
                }
                Ok(false)
            }
            FreeEnd::NotHeld | FreeEnd::CancelRequested => Ok(false),
        }
    }

    /// Sends the pending FINISHED events this node may claim now, and on a
    /// shared database, once it is settled, those whose claim lapsed, round
    /// after round until none is left (a round takes a bounded batch).
    async fn redeliver_stranded(&self, outbox: &OutboxDelivery) {
        drop(outbox.round().await);
        if !self.shared.store.several_mains() {
            return;
        }
        let scheduler = self.clone();
        let outbox = outbox.clone();
        let redelivery = tokio::spawn(async move {
            let mut tick = tokio::time::interval(scheduler.claims().renew_every());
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
