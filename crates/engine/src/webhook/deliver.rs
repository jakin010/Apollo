//! Sending a FINISHED event this instance holds the claim on, and renewing
//! the claims of the events being sent.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

use apollo_domain::TaskState;
use apollo_domain::task::{Task, TaskKind};
use apollo_storage::StorageError;
use apollo_storage::dto::PendingEvent;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use super::OutboxDelivery;
use super::delivering::Delivering;
use super::dto::TaskEvent;
use crate::dto::EventKind;
use crate::tasks::ResultReader;

/// What became of one attempt to send an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    /// The receiver took it, or none is owed: the task was deleted.
    Done,
    /// Not sent: the task couldn't be read, or the receiver failed.
    Failed,
}

impl OutboxDelivery {
    /// Sends `event`, whose delivery claim this instance holds: its finish
    /// wrote it with this instance's claim. Spawned, so it never holds up the
    /// caller; `None` when the event is being delivered here already.
    pub(crate) fn deliver(&self, event: PendingEvent) -> Option<JoinHandle<()>> {
        self.send(event, None)
    }

    /// Registers `event`'s delivery and spawns its sending. A send a round
    /// started (`turn` given) waits for a permit of `turn`, then goes ahead
    /// only if its claim still holds.
    pub(super) fn send(
        &self, event: PendingEvent, turn: Option<Arc<Semaphore>>,
    ) -> Option<JoinHandle<()>> {
        let delivering = Delivering::start(&self.inner, event)?;
        let delivery = self.clone();
        Some(tokio::spawn(async move {
            if let Some(turn) = turn {
                let _permit = turn.acquire_owned().await.ok();
                if delivery.still_held(&delivering.event).await {
                    delivery.attempts(&delivering).await;
                }
            } else {
                delivery.attempts(&delivering).await;
            }
        }))
    }

    /// Whether this instance still holds the claim on `event`, undelivered,
    /// renewing it. A round's claim can race a delivery here that sent the
    /// event and marked it delivered meanwhile (SQLite claims every event
    /// still undelivered, held or not): that one must not be sent again. A
    /// database that doesn't answer leaves the event to a later round.
    async fn still_held(&self, event: &PendingEvent) -> bool {
        let renewal = self.inner.store.renew_event_claims(
            &self.inner.holder,
            std::slice::from_ref(event),
            self.inner.ttl,
        );
        match renewal.await {
            Ok(kept) => {
                self.connected(true);
                if kept.first() == Some(&true) {
                    true
                } else {
                    tracing::debug!(task = %event.task_id, "webhook delivered meanwhile, or its claim taken over; not sending it");
                    false
                }
            }
            Err(e) => {
                self.connected(false);
                tracing::warn!(task = %event.task_id, error = %e, "could not check a webhook delivery claim; left for a later round");
                false
            }
        }
    }

    /// Tries to send the event a few times with backoff, marking it delivered
    /// once sent; hands its claim back after the last failed attempt, and
    /// stops once another instance has taken the claim over.
    async fn attempts(&self, delivering: &Delivering) {
        let task_id = delivering.event.task_id.as_str();
        for (attempt, delay) in (1..).zip(self.backoff.iter().copied()) {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if delivering.lost() {
                tracing::info!(task = %task_id, "another instance took the webhook delivery over");
                return;
            }
            if self.attempt(task_id, attempt).await == Sent::Done {
                self.mark_delivered(task_id).await;
                return;
            }
        }
        if let Err(e) = self
            .inner
            .store
            .release_event_claim(task_id, &self.inner.holder)
            .await
        {
            tracing::warn!(task = %task_id, error = %e, "could not hand back a webhook delivery");
        }
        tracing::warn!(task = %task_id, "webhook undelivered after retries; left pending for the next round");
    }

    /// Sends the task as it is stored now, as `Tasks.Get` returns it in the
    /// DEFAULT view, as its FINISHED event, a judge's with its passthrough. A
    /// deleted task gets none, also when it is deleted while it is read; only
    /// one deleted once the sending has begun may still go out.
    async fn attempt(&self, task_id: &str, attempt: u32) -> Sent {
        let store = self.inner.store.as_ref();
        let mut task = match store.get_task(task_id).await {
            Ok(Some(task)) if task.state != TaskState::Deleted => task,
            Ok(_) => return Sent::Done,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "webhook: could not read the task");
                return Sent::Failed;
            }
        };
        match ResultReader::new(store).fill(&mut task).await {
            Ok(true) if task.state != TaskState::Deleted => {}
            Ok(_) => return Sent::Done,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "webhook: could not read the task's results");
                return Sent::Failed;
            }
        }
        let passthrough = match self.passthrough(&task).await {
            Ok(Some(passthrough)) => passthrough,
            Ok(None) => return Sent::Done,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "webhook: could not read the task's passthrough");
                return Sent::Failed;
            }
        };
        // A fenced task keeps its data for a while, and a deleted Classify
        // reads as one without results.
        match store.get_task(task_id).await {
            Ok(Some(now)) if now.state != TaskState::Deleted => {}
            Ok(_) => return Sent::Done,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "webhook: could not read the task again");
                return Sent::Failed;
            }
        }
        let event = TaskEvent {
            kind: EventKind::Finished,
            task,
            attempt,
            passthrough,
        };
        let delivered = self.inner.sink.deliver(&event).await;
        self.inner.metrics.webhook("finished", delivered.is_ok());
        match delivered {
            Ok(()) => Sent::Done,
            Err(e) => {
                tracing::warn!(task = %task_id, attempt, error = %e, "webhook delivery failed");
                Sent::Failed
            }
        }
    }

    /// What `task`'s FINISHED event carries beside it: empty for a Classify,
    /// and `None` for a judge deleted or purged since its row was read.
    async fn passthrough(
        &self, task: &Task,
    ) -> Result<Option<BTreeMap<String, String>>, StorageError> {
        match task.kind {
            TaskKind::Classify => Ok(Some(BTreeMap::new())),
            TaskKind::Judge => self.inner.store.passthrough(&task.id).await,
        }
    }

    /// Marks the task's event delivered, if this instance still holds its
    /// delivery claim.
    async fn mark_delivered(&self, task_id: &str) {
        match self
            .inner
            .store
            .mark_event_delivered(task_id, &self.inner.holder)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                tracing::debug!(task = %task_id, "webhook already marked, or another instance had taken its delivery over");
            }
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "could not mark a webhook delivered");
            }
        }
    }

    /// Renews the delivery claims of the events being sent here, waiting a
    /// renewal period at most, and stops the deliveries whose claim another
    /// instance has taken over.
    pub(crate) async fn renew(&self) {
        let delivering: Vec<(PendingEvent, Arc<AtomicBool>)> = self
            .inner
            .delivering
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        if delivering.is_empty() {
            return;
        }
        let events: Vec<PendingEvent> = delivering.iter().map(|(e, _)| e.clone()).collect();
        let limit = self.renew_every();
        let renewal = self
            .inner
            .store
            .renew_event_claims(&self.inner.holder, &events, self.inner.ttl);
        match tokio::time::timeout(limit, renewal).await {
            Ok(Ok(kept)) => {
                self.connected(true);
                for ((event, lost), kept) in delivering.iter().zip(kept) {
                    if !kept && !lost.swap(true, Ordering::SeqCst) {
                        tracing::info!(task = %event.task_id, "lost a webhook delivery claim; leaving the delivery to its new holder");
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
