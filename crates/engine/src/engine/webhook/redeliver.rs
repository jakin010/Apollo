//! Taking and sending the finished webhooks still pending.

use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_storage::ClaimMode;

use crate::Engine;

/// The most finished webhooks this process delivers at once: their claims
/// are renewed in one go, which must fit in a renewal period.
pub(in crate::engine) const MAX_DELIVERING: usize = 512;

impl Engine {
    /// Take the delivery of the finished webhooks still pending that this
    /// instance may send, and send them. On a database only this process uses
    /// (SQLite) that is every one; on a shared one, those for this instance's
    /// receiver that nobody holds, and once this instance is settled those
    /// whose claim lapsed (their holder stopped). With webhooks off on a shared
    /// database it takes nothing: other instances' events are theirs to send.
    /// Returns whether more may be left (it took as many as it may at once).
    pub(crate) async fn redeliver_pending(&self) -> bool {
        // A stopping instance takes nothing new: its claims would lapse with
        // the delivery perhaps sent, and be sent again. A draining one is
        // about to stop.
        if self.inner.closing.load(Ordering::SeqCst) || !self.inner.lifecycle.taking_work() {
            return false;
        }
        let engine = self.current();
        let live = engine.live();
        let storage = &engine.inner.storage;
        let shared = storage.shared();
        // On a shared database no more than one renewal can keep up with;
        // SQLite renews nothing, and the deliveries wait for their turn.
        let room = if shared {
            MAX_DELIVERING.saturating_sub(
                self.inner
                    .deliveries
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .len(),
            )
        } else {
            i64::MAX as usize
        };
        if room == 0 {
            return true;
        }
        let (target, mode) = if shared {
            let Some(target) = live.webhook_target.as_deref() else {
                return false;
            };
            let mode = if engine.settled() {
                ClaimMode::Expired
            } else {
                ClaimMode::Open
            };
            (Some(target), mode)
        } else {
            (None, ClaimMode::Force)
        };
        let pending = match storage
            .claim_pending_webhooks(
                &engine.inner.holder,
                target,
                mode,
                engine.inner.lease_ttl,
                room,
            )
            .await
        {
            Ok(pending) => {
                if shared {
                    engine.connected(true);
                }
                pending
            }
            Err(e) => {
                if shared {
                    engine.connected(false);
                }
                tracing::warn!(error = %e, "redelivery: could not claim pending webhooks");
                return false;
            }
        };
        let more = pending.len() >= room;
        // Stopping (or draining) meanwhile: give them back rather than leave
        // them to lapse.
        if self.inner.closing.load(Ordering::SeqCst) || !self.inner.lifecycle.taking_work() {
            for p in &pending {
                if let Err(e) = storage
                    .release_webhook_claim(&p.task_id, p.item_index, &engine.inner.holder)
                    .await
                {
                    tracing::warn!(task = %p.task_id, item = p.item_index, error = %e, "redelivery: could not hand a webhook back; its claim lapses");
                }
            }
            return false;
        }
        if !pending.is_empty() {
            tracing::debug!(count = pending.len(), "redelivering pending webhooks");
        }
        for p in pending {
            engine.deliver_webhook(&p.task_id, p.item_index).await;
        }
        more
    }

    /// Start the periodic redelivery loop: every `[webhook].redelivery_secs`,
    /// re-attempt every finished item whose webhook event is still
    /// undelivered. The interval is read from the current config each time, so
    /// a reload that adds, removes or retimes the webhook applies; while there
    /// is no webhook (or the interval is zero) the loop only checks back.
    pub(crate) fn spawn_redelivery(&self) {
        /// How often to look again while redelivery is off.
        const IDLE_CHECK: Duration = Duration::from_secs(30);
        let engine = self.clone();
        tokio::spawn(async move {
            loop {
                let live = engine.live();
                let secs = match (&live.webhook, &live.config.webhook) {
                    (Some(_), Some(w)) => w.redelivery_secs,
                    _ => 0,
                };
                drop(live);
                if secs == 0 {
                    tokio::time::sleep(IDLE_CHECK).await;
                    continue;
                }
                tokio::time::sleep(Duration::from_secs(secs.into())).await;
                // A backlog is taken a bounded batch at a time.
                while engine.redeliver_pending().await {
                    tokio::time::sleep(engine.renew_every()).await;
                }
            }
        });
    }
}
