//! [`Bumping`]: the new [`Storage`] announcing each stored change to a task
//! to the watches, as a [`WatchBump`].

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;

use apollo_domain::slot::Slot;
use apollo_domain::task::Task;
use apollo_domain::value::{Sample, Value};
use apollo_domain::{BlockedHash, BlocklistChange, ListHeader, Revocation, TaskError, TaskState};
use apollo_storage::dto::{
    Claimable, DeletedTask, Held, ListVersion, PendingEvent, Renewal, RequestMatch, SharedKey,
    TaskCursor, TaskInput, TaskPage, TaskQuery, Update,
};
use apollo_storage::store::{
    AuthStore, BlocklistStore, CacheStore, LeaseStore, OutboxStore, ResultStore, RevisionStore,
    SampleStore, Storage, TaskInputStore, TaskStore,
};
use apollo_storage::{ClaimMode, Delivery, Fence, Lease, StorageError};

use super::progress_watch::WatchBump;

/// Bumps queued per watch before it lags (a lagging watch reads the task's
/// results again).
pub(crate) const BUMP_BUFFER: usize = 1024;

/// A [`Storage`] that sends a [`WatchBump`] on `bumps` after each write that
/// changed a task: one per `write_batch` that wrote, and one per task-row
/// write that landed (a state move, a cancel request, a finish, a delete).
/// Every write of the engine goes through it, so none can forget to bump.
pub(crate) struct Bumping {
    inner: Arc<dyn Storage>,
    bumps: broadcast::Sender<WatchBump>,
}

impl Bumping {
    pub(crate) fn new(inner: Arc<dyn Storage>, bumps: broadcast::Sender<WatchBump>) -> Self {
        Self { inner, bumps }
    }

    fn bump_if(&self, changed: bool, bump: impl FnOnce() -> WatchBump) {
        if changed {
            // An error only means nobody watches.
            let _ = self.bumps.send(bump());
        }
    }
}

#[async_trait::async_trait]
impl TaskStore for Bumping {
    async fn create_task(
        &self, task: &Task, input: &TaskInput, lease: Option<&Lease<'_>>, pin: Option<&str>,
    ) -> Result<(), StorageError> {
        self.inner.create_task(task, input, lease, pin).await
    }
    async fn get_task(&self, id: &str) -> Result<Option<Task>, StorageError> {
        self.inner.get_task(id).await
    }
    async fn task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<RequestMatch>, StorageError> {
        self.inner.task_by_request(owner, request_id).await
    }
    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, StorageError> {
        self.inner.list_tasks(query).await
    }
    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>, StorageError> {
        self.inner.count_tasks_by_state().await
    }
    async fn set_task_state(
        &self, id: &str, state: TaskState, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        let written = self.inner.set_task_state(id, state, fence).await?;
        self.bump_if(written, || WatchBump::task(id));
        Ok(written)
    }
    async fn request_cancel(&self, id: &str) -> Result<bool, StorageError> {
        let requested = self.inner.request_cancel(id).await?;
        self.bump_if(requested, || WatchBump::task(id));
        Ok(requested)
    }
    async fn finish_task(
        &self, id: &str, state: TaskState, error: Option<&TaskError>,
        threshold_version: Option<u64>, fence: Fence<'_>, delivery: Delivery<'_>,
    ) -> Result<bool, StorageError> {
        let finished = self
            .inner
            .finish_task(id, state, error, threshold_version, fence, delivery)
            .await?;
        self.bump_if(finished, || WatchBump::task(id));
        Ok(finished)
    }
    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>, StorageError> {
        // Also on an error: the task may be a tombstone already, or the
        // delete may have landed.
        let deleted = self.inner.delete_task(id).await;
        self.bump_if(true, || WatchBump::task(id));
        deleted
    }
    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64, StorageError> {
        self.inner.purge_finished_before(cutoff_unix_secs).await
    }
}

#[async_trait::async_trait]
impl TaskInputStore for Bumping {
    async fn task_input(&self, task_id: &str) -> Result<Option<TaskInput>, StorageError> {
        self.inner.task_input(task_id).await
    }
}

#[async_trait::async_trait]
impl RevisionStore for Bumping {
    async fn put_revision(&self, hash: &str, plan: &[u8]) -> Result<(), StorageError> {
        self.inner.put_revision(hash, plan).await
    }
    async fn revision(&self, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.inner.revision(hash).await
    }
}

#[async_trait::async_trait]
impl ResultStore for Bumping {
    async fn write_batch(
        &self, task_id: &str, fence: Fence<'_>, updates: &[(Slot, Update)],
    ) -> Result<bool, StorageError> {
        let written = self.inner.write_batch(task_id, fence, updates).await?;
        self.bump_if(written, || WatchBump::batch(task_id, updates));
        Ok(written)
    }
    async fn results(&self, task_id: &str) -> Result<Vec<(Slot, Update)>, StorageError> {
        self.inner.results(task_id).await
    }
}

#[async_trait::async_trait]
impl SampleStore for Bumping {
    async fn append_samples(
        &self, task_id: &str, slot: &Slot, mr1: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .append_samples(task_id, slot, mr1, samples, fence)
            .await
    }
    async fn load_samples(
        &self, task_id: &str, slot: &Slot,
    ) -> Result<Vec<(Sample, Option<String>)>, StorageError> {
        self.inner.load_samples(task_id, slot).await
    }
}

#[async_trait::async_trait]
impl LeaseStore for Bumping {
    fn shared(&self) -> bool {
        self.inner.shared()
    }
    async fn claimable_tasks(
        &self, mode: ClaimMode, node: &str, skip: &[String], grace: Duration,
        after: Option<&TaskCursor>, limit: usize,
    ) -> Result<Vec<Claimable>, StorageError> {
        self.inner
            .claimable_tasks(mode, node, skip, grace, after, limit)
            .await
    }
    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<u32>, StorageError> {
        self.inner.claim_task(id, lease, mode, grace).await
    }
    async fn renew_claims(
        &self, held: &[Held], ttl: Duration,
    ) -> Result<Vec<Renewal>, StorageError> {
        self.inner.renew_claims(held, ttl).await
    }
    async fn release_claims(&self, held: &[Held]) -> Result<u64, StorageError> {
        self.inner.release_claims(held).await
    }
}

#[async_trait::async_trait]
impl OutboxStore for Bumping {
    async fn pending_events(&self) -> Result<Vec<PendingEvent>, StorageError> {
        self.inner.pending_events().await
    }
    async fn count_pending_events(&self) -> Result<u64, StorageError> {
        self.inner.count_pending_events().await
    }
    async fn claim_pending_events(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingEvent>, StorageError> {
        self.inner
            .claim_pending_events(holder, target, mode, ttl, limit)
            .await
    }
    async fn renew_event_claims(
        &self, holder: &str, events: &[PendingEvent], ttl: Duration,
    ) -> Result<Vec<bool>, StorageError> {
        self.inner.renew_event_claims(holder, events, ttl).await
    }
    async fn release_event_claim(&self, task_id: &str, holder: &str) -> Result<bool, StorageError> {
        self.inner.release_event_claim(task_id, holder).await
    }
    async fn mark_event_delivered(
        &self, task_id: &str, holder: &str,
    ) -> Result<bool, StorageError> {
        self.inner.mark_event_delivered(task_id, holder).await
    }
}

#[async_trait::async_trait]
impl CacheStore for Bumping {
    async fn cache_lookup(
        &self, content_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<Value>, StorageError> {
        self.inner
            .cache_lookup(content_hash, model, sr1, fresh_after)
            .await
    }
    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, sr1: &str, output: &Value,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .cache_store(task_id, content_hash, model, sr1, output, fence)
            .await
    }
    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<String>, StorageError> {
        self.inner
            .url_cache_lookup(url_hash, model, sr1, fresh_after)
            .await
    }
    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, sr1: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .url_cache_store(task_id, url_hash, model, sr1, content_hash, fence)
            .await
    }
    async fn purge_cache_before(&self, cutoff: i64) -> Result<u64, StorageError> {
        self.inner.purge_cache_before(cutoff).await
    }
}

#[async_trait::async_trait]
impl BlocklistStore for Bumping {
    async fn blocklist_create(&self, list: &str) -> Result<ListHeader, StorageError> {
        self.inner.blocklist_create(list).await
    }
    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>, StorageError> {
        self.inner.blocklist_header(list).await
    }
    async fn blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion, StorageError> {
        self.inner.blocklist_apply(list, adds, removes, actor).await
    }
    async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(ListVersion, Vec<String>), StorageError> {
        self.inner
            .blocklist_remove_reference(list, reference, actor)
            .await
    }
    async fn blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>, StorageError> {
        self.inner.blocklist_changes(list, after, limit).await
    }
    async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>, StorageError> {
        self.inner.blocklist_page(list, after_hash, limit).await
    }
    async fn blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<BlockedHash>, StorageError> {
        self.inner.blocklist_get(list, hash).await
    }
}

#[async_trait::async_trait]
impl AuthStore for Bumping {
    async fn auth_key(&self) -> Result<Option<SharedKey>, StorageError> {
        self.inner.auth_key().await
    }
    async fn publish_auth_key(
        &self, public_key: &str, node: &str,
    ) -> Result<SharedKey, StorageError> {
        self.inner.publish_auth_key(public_key, node).await
    }
    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<(), StorageError> {
        self.inner.replace_auth_key(public_key, node).await
    }
    async fn add_revocation(&self, revocation: &Revocation) -> Result<(), StorageError> {
        self.inner.add_revocation(revocation).await
    }
    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool, StorageError> {
        self.inner.remove_revocation(revocation).await
    }
    async fn revocations(&self) -> Result<Vec<Revocation>, StorageError> {
        self.inner.revocations().await
    }
}
