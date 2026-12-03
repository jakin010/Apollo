use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use apollo_domain::{ItemState, ModelResult, Task, TaskState};
use apollo_storage::{
    ClaimMode, Claimable, Fence, Held, Lease, Renewal, Storage, StorageError, TaskCursor, TaskPage,
    TaskQuery,
};

/// A store that fails the next `failures` writes of a finished task state, as
/// when the database drops the connection then; the next `hash_failures`
/// content-hash writes; and the next `delete_failures` deletes, once they have
/// landed. Everything else goes to `inner`.
pub struct FailFinish {
    pub inner: Arc<dyn Storage>,
    pub failures: Arc<AtomicU32>,
    pub hash_failures: Arc<AtomicU32>,
    pub delete_failures: Arc<AtomicU32>,
}

impl FailFinish {
    pub fn new(inner: Arc<dyn Storage>, failures: u32) -> Self {
        Self {
            inner,
            failures: Arc::new(AtomicU32::new(failures)),
            hash_failures: Arc::default(),
            delete_failures: Arc::default(),
        }
    }
}

/// Whether to fail this time: one fewer left to fail.
fn fails(left: &AtomicU32) -> bool {
    left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

#[async_trait::async_trait]
impl Storage for FailFinish {
    async fn migrate(&self) -> Result<(), StorageError> {
        self.inner.migrate().await
    }
    async fn create_task(
        &self, task: &Task, lease: Option<&Lease<'_>>, pin: Option<&str>,
    ) -> Result<(), StorageError> {
        self.inner.create_task(task, lease, pin).await
    }
    async fn get_task(&self, id: &str) -> Result<Option<Task>, StorageError> {
        self.inner.get_task(id).await
    }
    async fn set_task_state(
        &self, id: &str, state: TaskState, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        let fail = state.is_terminal() && fails(&self.failures);
        if fail {
            return Err(StorageError::Surreal("Connection reset".into()));
        }
        self.inner.set_task_state(id, state, fence).await
    }
    async fn cancel_task_if_active(&self, id: &str) -> Result<bool, StorageError> {
        self.inner.cancel_task_if_active(id).await
    }
    async fn set_item_state(
        &self, task_id: &str, item: usize, state: ItemState,
        error: Option<&apollo_domain::TaskError>, fence: Fence<'_>,
        delivery: apollo_storage::Delivery<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .set_item_state(task_id, item, state, error, fence, delivery)
            .await
    }
    async fn set_item_failed(
        &self, task_id: &str, item: usize, error: &apollo_domain::TaskError, models: &[String],
        fence: Fence<'_>, delivery: apollo_storage::Delivery<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .set_item_failed(task_id, item, error, models, fence, delivery)
            .await
    }
    async fn find_task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<String>, StorageError> {
        self.inner.find_task_by_request(owner, request_id).await
    }
    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, StorageError> {
        self.inner.list_tasks(query).await
    }
    async fn upsert_model_result(
        &self, task_id: &str, item: usize, label: &str, result: &ModelResult, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .upsert_model_result(task_id, item, label, result, fence)
            .await
    }
    async fn append_samples(
        &self, task_id: &str, item: usize, label: &str, samples: &[apollo_domain::Sample],
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .append_samples(task_id, item, label, samples, fence)
            .await
    }
    async fn load_samples(
        &self, task_id: &str, item: usize, label: &str,
    ) -> Result<Vec<apollo_domain::Sample>, StorageError> {
        self.inner.load_samples(task_id, item, label).await
    }
    async fn set_steps_completed(
        &self, task_id: &str, item: usize, label: &str, steps: u32, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .set_steps_completed(task_id, item, label, steps, fence)
            .await
    }
    async fn steps_completed(
        &self, task_id: &str, item: usize, label: &str,
    ) -> Result<u32, StorageError> {
        self.inner.steps_completed(task_id, item, label).await
    }
    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>, StorageError> {
        self.inner.count_tasks_by_state().await
    }
    async fn load_incomplete_tasks(&self) -> Result<Vec<Task>, StorageError> {
        self.inner.load_incomplete_tasks().await
    }
    async fn increment_attempts(&self, id: &str) -> Result<u32, StorageError> {
        self.inner.increment_attempts(id).await
    }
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
    async fn claim_pending_webhooks(
        &self, holder: &str, target: Option<&str>, mode: apollo_storage::ClaimMode,
        ttl: std::time::Duration, limit: usize,
    ) -> Result<Vec<apollo_storage::PendingWebhook>, StorageError> {
        self.inner
            .claim_pending_webhooks(holder, target, mode, ttl, limit)
            .await
    }
    async fn renew_webhook_claims(
        &self, holder: &str, items: &[apollo_storage::PendingWebhook], ttl: std::time::Duration,
    ) -> Result<Vec<bool>, StorageError> {
        self.inner.renew_webhook_claims(holder, items, ttl).await
    }
    async fn release_webhook_claim(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool, StorageError> {
        self.inner
            .release_webhook_claim(task_id, item, holder)
            .await
    }
    async fn auth_key(&self) -> Result<Option<apollo_storage::SharedKey>, StorageError> {
        self.inner.auth_key().await
    }
    async fn publish_auth_key(
        &self, public_key: &str, node: &str,
    ) -> Result<apollo_storage::SharedKey, StorageError> {
        self.inner.publish_auth_key(public_key, node).await
    }
    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<(), StorageError> {
        self.inner.replace_auth_key(public_key, node).await
    }
    async fn add_revocation(
        &self, revocation: &apollo_domain::Revocation,
    ) -> Result<(), StorageError> {
        self.inner.add_revocation(revocation).await
    }
    async fn remove_revocation(
        &self, revocation: &apollo_domain::Revocation,
    ) -> Result<bool, StorageError> {
        self.inner.remove_revocation(revocation).await
    }
    async fn revocations(&self) -> Result<Vec<apollo_domain::Revocation>, StorageError> {
        self.inner.revocations().await
    }
    async fn blocklist_create(
        &self, list: &str,
    ) -> Result<apollo_domain::ListHeader, StorageError> {
        self.inner.blocklist_create(list).await
    }
    async fn blocklist_header(
        &self, list: &str,
    ) -> Result<Option<apollo_domain::ListHeader>, StorageError> {
        self.inner.blocklist_header(list).await
    }
    async fn blocklist_apply(
        &self, list: &str, adds: &[apollo_domain::BlockedHash], removes: &[String], actor: &str,
    ) -> Result<apollo_storage::ListVersion, StorageError> {
        self.inner.blocklist_apply(list, adds, removes, actor).await
    }
    async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(apollo_storage::ListVersion, Vec<String>), StorageError> {
        self.inner
            .blocklist_remove_reference(list, reference, actor)
            .await
    }
    async fn blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<apollo_domain::BlocklistChange>, StorageError> {
        self.inner.blocklist_changes(list, after, limit).await
    }
    async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<apollo_domain::BlockedHash>, StorageError> {
        self.inner.blocklist_page(list, after_hash, limit).await
    }
    async fn blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<apollo_domain::BlockedHash>, StorageError> {
        self.inner.blocklist_get(list, hash).await
    }
    async fn count_pending_webhooks(&self) -> Result<u64, StorageError> {
        self.inner.count_pending_webhooks().await
    }

    async fn items_pending_webhook(
        &self,
    ) -> Result<Vec<apollo_storage::PendingWebhook>, StorageError> {
        self.inner.items_pending_webhook().await
    }
    async fn mark_webhook_delivered(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool, StorageError> {
        self.inner
            .mark_webhook_delivered(task_id, item, holder)
            .await
    }
    async fn set_item_retries(
        &self, task_id: &str, item: usize, retries: u32, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .set_item_retries(task_id, item, retries, fence)
            .await
    }
    async fn set_item_content_hash(
        &self, task_id: &str, item: usize, content_hash: &str, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        if fails(&self.hash_failures) {
            return Err(StorageError::Surreal("write conflict".into()));
        }
        self.inner
            .set_item_content_hash(task_id, item, content_hash, fence)
            .await
    }
    async fn set_item_stopped_by(
        &self, task_id: &str, item: usize, model: Option<&str>, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .set_item_stopped_by(task_id, item, model, fence)
            .await
    }
    async fn set_item_pipeline_revision(
        &self, task_id: &str, item: usize, revision: &str, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .set_item_pipeline_revision(task_id, item, revision, fence)
            .await
    }
    async fn delete_task(
        &self, id: &str,
    ) -> Result<Option<apollo_storage::DeletedTask>, StorageError> {
        let deleted = self.inner.delete_task(id).await;
        if fails(&self.delete_failures) {
            return Err(StorageError::Contended("write conflict".into()));
        }
        deleted
    }
    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64, StorageError> {
        self.inner.purge_finished_before(cutoff_unix_secs).await
    }
    async fn cache_lookup(
        &self, content_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<apollo_domain::ModelOutput>, StorageError> {
        self.inner
            .cache_lookup(content_hash, model, revision, fresh_after)
            .await
    }
    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, revision: &str,
        output: &apollo_domain::ModelOutput, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .cache_store(task_id, content_hash, model, revision, output, fence)
            .await
    }
    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<String>, StorageError> {
        self.inner
            .url_cache_lookup(url_hash, model, revision, fresh_after)
            .await
    }
    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, revision: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .url_cache_store(task_id, url_hash, model, revision, content_hash, fence)
            .await
    }
    async fn purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64, StorageError> {
        self.inner.purge_cache_before(cutoff_unix_secs).await
    }
}
