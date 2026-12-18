use std::time::Duration;

use async_trait::async_trait;

use crate::ClaimMode;
use crate::dto::PendingEvent;
use crate::error::Result;

/// FINISHED events waiting for delivery, and their delivery claims. A task's
/// event is written when it finishes
/// ([`TaskStore::finish_task`](super::TaskStore::finish_task)); claim times
/// come from the database's clock.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait OutboxStore: Send + Sync {
    /// Every event not delivered yet, whoever is delivering it (for status
    /// and metrics), oldest first.
    async fn pending_events(&self) -> Result<Vec<PendingEvent>>;

    /// How many events [`pending_events`](Self::pending_events) gives.
    async fn count_pending_events(&self) -> Result<u64>;

    /// Claims up to `limit` of the events not delivered yet, in no particular
    /// order, for `holder` to deliver, for `ttl`: those whose delivery claim
    /// `mode` may take, for receiver `target` (or any, with `None`; an event
    /// stored for any receiver goes to every one). Returns the events
    /// claimed; one that another claimer took at the same moment is not.
    async fn claim_pending_events(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingEvent>>;

    /// Renews `holder`'s delivery claims on `events` for `ttl`, saying for
    /// each (in order) whether `holder` still holds it.
    async fn renew_event_claims(
        &self, holder: &str, events: &[PendingEvent], ttl: Duration,
    ) -> Result<Vec<bool>>;

    /// Hands back `holder`'s delivery claim on the task's event (its delivery
    /// failed), so any instance may deliver it. Returns whether `holder` held
    /// it.
    async fn release_event_claim(&self, task_id: &str, holder: &str) -> Result<bool>;

    /// Marks the task's event delivered, only while `holder` holds its
    /// delivery claim. Returns whether it did.
    async fn mark_event_delivered(&self, task_id: &str, holder: &str) -> Result<bool>;
}
