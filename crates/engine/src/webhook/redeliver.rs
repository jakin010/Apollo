//! Claiming and sending the FINISHED events still pending.

use std::sync::PoisonError;

use apollo_storage::ClaimMode;
use tokio::task::JoinHandle;

use super::OutboxDelivery;
use super::outbox_delivery::MAX_DELIVERING;

/// What one [`OutboxDelivery::round`] did.
pub(crate) struct Round {
    /// It took as many events as it may at once: more may be left.
    pub(crate) more: bool,
    /// The sends it started, one per event it claimed and isn't sending
    /// already.
    pub(crate) sends: Vec<JoinHandle<()>>,
}

impl OutboxDelivery {
    /// Claims the pending events this instance may send, and starts sending
    /// them. On a database only this process uses (SQLite) that is every one;
    /// on a shared one, those for this instance's receiver that nobody holds,
    /// and once this instance is settled also those whose claim lapsed (their
    /// holder stopped renewing it). An instance that takes no more work
    /// (draining, stopping) claims nothing: its claims could lapse with the
    /// event perhaps sent, and be sent again.
    pub(crate) async fn round(&self) -> Round {
        let none = Round {
            more: false,
            sends: Vec::new(),
        };
        if !self.inner.lifecycle.taking_work() {
            return none;
        }
        let store = &self.inner.store;
        let shared = store.several_mains();
        // On a shared database no more than one renewal can keep up with;
        // SQLite renews nothing that another process could take, and the
        // sends wait for their turn.
        let room = if shared {
            MAX_DELIVERING.saturating_sub(
                self.inner
                    .delivering
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len(),
            )
        } else {
            i64::MAX as usize
        };
        if room == 0 {
            return Round {
                more: true,
                sends: Vec::new(),
            };
        }
        let (target, mode) = if shared {
            let mode = if self.settled() {
                ClaimMode::Expired
            } else {
                ClaimMode::Open
            };
            (Some(self.inner.target.as_str()), mode)
        } else {
            (None, ClaimMode::Force)
        };
        let claimed = store
            .claim_pending_events(&self.inner.holder, target, mode, self.inner.ttl, room)
            .await;
        let pending = match claimed {
            Ok(pending) => {
                self.connected(true);
                pending
            }
            Err(e) => {
                self.connected(false);
                tracing::warn!(error = %e, "redelivery: could not claim pending webhooks");
                return none;
            }
        };
        let more = pending.len() >= room;
        // Draining or stopping meanwhile: hand them back rather than leave
        // them to lapse.
        if !self.inner.lifecycle.taking_work() {
            for event in &pending {
                if let Err(e) = store
                    .release_event_claim(&event.task_id, &self.inner.holder)
                    .await
                {
                    tracing::warn!(task = %event.task_id, error = %e, "redelivery: could not hand a webhook back; its claim lapses");
                }
            }
            return none;
        }
        if !pending.is_empty() {
            tracing::debug!(count = pending.len(), "redelivering pending webhooks");
        }
        let sends = pending
            .into_iter()
            .filter_map(|event| self.send(event, Some(self.inner.turns.clone())))
            .collect();
        Round { more, sends }
    }
}
