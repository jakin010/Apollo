//! Delivering finished webhooks, and renewing the claims to deliver them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use apollo_storage::{Delivery, PendingWebhook};

use tokio::sync::Semaphore;

use super::Delivering;
use super::push::Pushed;
use crate::Engine;
use crate::dto::EventKind;
use crate::live::Live;

impl Engine {
    /// What a write that finishes an item records about its finished webhook:
    /// with webhooks on, this process's claim to deliver it, for the current
    /// webhook's receiver; otherwise delivered (nothing is kept to send).
    pub(crate) fn delivery<'a>(&'a self, live: &'a Live) -> Delivery<'a> {
        match &live.webhook_target {
            Some(target) => Delivery::Claim {
                holder: &self.inner.holder,
                target,
                ttl: self.inner.lease_ttl,
            },
            None => Delivery::Off,
        }
    }

    /// Fire the finished event for a terminal item, whose delivery claim this
    /// process holds (its finishing write stamped it, or a redelivery pass
    /// took it). Spawned so it never blocks the scheduler; retries a few times
    /// with backoff and marks the item delivered on success. Otherwise it
    /// hands the claim back, leaving the item to the redelivery loop of any
    /// instance with the same receiver (and, ultimately, restart recovery).
    /// It stops once another instance has taken the claim over. With webhooks
    /// off the item is marked delivered at once: nothing is kept to send once
    /// they're on again. At most [`MAX_DELIVERING`](super::redeliver::MAX_DELIVERING)
    /// run at once.
    pub(crate) async fn deliver_webhook(&self, task_id: &str, item_index: usize) {
        if let Some(delivering) = self.start_delivery(task_id, item_index) {
            let turn = Arc::clone(&self.inner.redeliveries);
            self.send_on_turn(delivering, Some(turn)).await;
        }
    }

    /// Register the delivery of an item's finished webhook, as soon as its
    /// finishing write won: from then on its claim is renewed, also while the
    /// task is rolled up. `None` if this process is delivering it already.
    pub(crate) fn start_delivery(&self, task_id: &str, item_index: usize) -> Option<Delivering> {
        Delivering::start(&self.inner, task_id, item_index)
    }

    /// Send the finished webhook `delivering` registered (see
    /// [`Engine::deliver_webhook`]).
    pub(crate) async fn send_webhook(&self, delivering: Delivering) {
        self.send_on_turn(delivering, None).await;
    }

    /// [`Engine::send_webhook`], once `turn` has a permit.
    async fn send_on_turn(&self, delivering: Delivering, turn: Option<Arc<Semaphore>>) {
        // The current webhook, also for a task pinned to an older config.
        let engine = self.current();
        let (task_id, item_index) = delivering.key.clone();
        if engine.live().webhook.is_none() {
            engine.mark_delivered(&task_id, item_index).await;
            return;
        }
        tokio::spawn(async move {
            let _permit = match turn {
                Some(turn) => turn.acquire_owned().await.ok(),
                None => None,
            };
            for (attempt, delay) in (1..).zip([0u64, 1, 3]) {
                if delay > 0 {
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                }
                if delivering.lost() {
                    tracing::info!(task = %task_id, item = item_index, "another instance took the webhook delivery over");
                    return;
                }
                let pushed = engine
                    .push_webhook(&task_id, item_index, EventKind::Finished, attempt)
                    .await;
                // Sent, or webhooks were turned off meanwhile.
                if pushed != Pushed::Failed {
                    engine.mark_delivered(&task_id, item_index).await;
                    return;
                }
            }
            if let Err(e) = engine
                .inner
                .storage
                .release_webhook_claim(&task_id, item_index, &engine.inner.holder)
                .await
            {
                tracing::warn!(task = %task_id, item = item_index, error = %e, "could not hand back a webhook delivery");
            }
            tracing::warn!(
                task = %task_id, item = item_index,
                "webhook undelivered after retries; left pending for redelivery"
            );
        });
    }

    /// Mark an item's webhook delivered, if this process still holds its
    /// delivery claim.
    async fn mark_delivered(&self, task_id: &str, item_index: usize) {
        match self
            .inner
            .storage
            .mark_webhook_delivered(task_id, item_index, &self.inner.holder)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                tracing::debug!(task = %task_id, item = item_index, "webhook already marked, or another instance had taken its delivery over");
            }
            Err(e) => {
                tracing::warn!(task = %task_id, item = item_index, error = %e, "could not mark a webhook delivered");
            }
        }
    }

    /// Renew the delivery claims of the webhooks this process is delivering,
    /// waiting a renewal period at most, and stop the deliveries whose claim
    /// another instance has taken over.
    pub(crate) async fn renew_deliveries(&self) {
        let delivering: Vec<(PendingWebhook, Arc<AtomicBool>)> = self
            .inner
            .deliveries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|((task_id, item_index), lost)| {
                let item = PendingWebhook {
                    task_id: task_id.clone(),
                    item_index: *item_index,
                };
                (item, lost.clone())
            })
            .collect();
        if delivering.is_empty() {
            return;
        }
        let items: Vec<PendingWebhook> = delivering.iter().map(|(p, _)| p.clone()).collect();
        let limit = self.renew_every();
        let renewal = self
            .inner
            .storage
            .renew_webhook_claims(&self.inner.holder, &items, self.inner.lease_ttl);
        match tokio::time::timeout(limit, renewal).await {
            Ok(Ok(kept)) => {
                for ((p, lost), kept) in delivering.iter().zip(kept) {
                    if !kept && !lost.swap(true, Ordering::SeqCst) {
                        tracing::info!(task = %p.task_id, item = p.item_index, "lost a webhook delivery claim; leaving the delivery to its new holder");
                    }
                }
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not renew webhook delivery claims");
                self.connected(false);
            }
            Err(_) => {
                tracing::warn!(after = ?limit, "renewing webhook delivery claims timed out");
                self.connected(false);
            }
        }
    }
}
