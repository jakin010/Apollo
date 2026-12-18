use std::time::Duration;

use async_trait::async_trait;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::opt::auth::Root;

use apollo_config::SurrealdbConfig;
use apollo_domain::{
    BlockedHash, BlocklistChange, ItemState, ListHeader, ModelOutput, ModelResult, Revocation,
    Sample, Task, TaskError, TaskState,
};

use crate::error::{Result, StorageError};
use crate::{
    ClaimMode, Claimable, DeletedTask, Delivery, Fence, Held, Lease, ListVersion, PendingWebhook,
    Renewal, SharedKey, Storage, TaskCursor, TaskPage, TaskQuery,
};

/// SurrealDB-backed [`Storage`].
pub struct SurrealStorage {
    pub(super) db: Surreal<Any>,
}

impl SurrealStorage {
    /// Connect to `[database.surrealdb].url` (any scheme the SDK supports: ws,
    /// wss, http, https), sign in as root if credentials are given, and select the
    /// configured namespace + database. The connection is established eagerly so a
    /// misconfiguration fails fast at startup.
    pub async fn connect(cfg: &SurrealdbConfig) -> Result<Self> {
        let db = surrealdb::engine::any::connect(cfg.url.clone()).await?;
        if let (Some(user), Some(pass)) = (cfg.user.as_ref(), cfg.password.as_ref()) {
            db.signin(Root {
                username: user.clone(),
                password: pass.expose().to_owned(),
            })
            .await?;
        }
        db.use_ns(cfg.namespace.clone())
            .use_db(cfg.database.clone())
            .await?;
        Ok(Self { db })
    }

    /// [`connect`](Self::connect) within `[database].timeout` (seconds; 0: no
    /// limit), so a host that doesn't answer fails the start instead of
    /// hanging it.
    pub(crate) async fn connect_within(cfg: &SurrealdbConfig, timeout: u32) -> Result<Self> {
        let connect = Self::connect(cfg);
        match timeout {
            0 => connect.await,
            secs => {
                let limit = Duration::from_secs(secs.into());
                tokio::time::timeout(limit, connect)
                    .await
                    .unwrap_or(Err(StorageError::Timeout(limit)))
            }
        }
    }
}

// Each call goes to the part in the sibling file of its concern. The parts'
// names differ from the trait's, so a missing part doesn't compile instead of
// calling itself.
#[async_trait]
impl Storage for SurrealStorage {
    async fn migrate(&self) -> Result<()> {
        self.surreal_migrate().await
    }

    async fn create_task(
        &self, task: &Task, lease: Option<&Lease<'_>>, pin: Option<&str>,
    ) -> Result<()> {
        self.surreal_create_task(task, lease, pin).await
    }

    async fn get_task(&self, id: &str) -> Result<Option<Task>> {
        self.load_task(id).await
    }

    async fn set_task_state(&self, id: &str, state: TaskState, fence: Fence<'_>) -> Result<bool> {
        self.surreal_set_task_state(id, state, fence).await
    }

    async fn cancel_task_if_active(&self, id: &str) -> Result<bool> {
        self.surreal_cancel_task_if_active(id).await
    }

    async fn set_item_state(
        &self, task_id: &str, item: usize, state: ItemState, error: Option<&TaskError>,
        fence: Fence<'_>, delivery: Delivery<'_>,
    ) -> Result<bool> {
        self.surreal_set_item_state(task_id, item, state, error, fence, delivery)
            .await
    }

    async fn set_item_failed(
        &self, task_id: &str, item: usize, error: &TaskError, models: &[String], fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool> {
        self.surreal_set_item_failed(task_id, item, error, models, fence, delivery)
            .await
    }

    async fn upsert_model_result(
        &self, task_id: &str, item: usize, label: &str, result: &ModelResult, fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_upsert_model_result(task_id, item, label, result, fence)
            .await
    }

    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>> {
        self.surreal_delete_task(id).await
    }

    async fn append_samples(
        &self, task_id: &str, item: usize, label: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_append_samples(task_id, item, label, samples, fence)
            .await
    }

    async fn load_samples(&self, task_id: &str, item: usize, label: &str) -> Result<Vec<Sample>> {
        self.surreal_load_samples(task_id, item, label).await
    }

    async fn find_task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<String>> {
        self.surreal_find_task_by_request(owner, request_id).await
    }

    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
        self.surreal_list_tasks(query).await
    }

    async fn set_steps_completed(
        &self, task_id: &str, item: usize, label: &str, steps: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_set_steps_completed(task_id, item, label, steps, fence)
            .await
    }

    async fn steps_completed(&self, task_id: &str, item: usize, label: &str) -> Result<u32> {
        self.surreal_steps_completed(task_id, item, label).await
    }

    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>> {
        self.surreal_count_tasks_by_state().await
    }

    async fn load_incomplete_tasks(&self) -> Result<Vec<Task>> {
        self.surreal_load_incomplete_tasks().await
    }

    async fn increment_attempts(&self, id: &str) -> Result<u32> {
        self.surreal_increment_attempts(id).await
    }

    fn shared(&self) -> bool {
        true
    }

    async fn claimable_tasks(
        &self, mode: ClaimMode, node: &str, skip: &[String], grace: Duration,
        after: Option<&TaskCursor>, limit: usize,
    ) -> Result<Vec<Claimable>> {
        self.surreal_claimable_tasks(mode, node, skip, grace, after, limit)
            .await
    }

    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<u32>> {
        self.surreal_claim_task(id, lease, mode, grace).await
    }

    async fn renew_claims(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewal>> {
        self.surreal_renew_claims(held, ttl).await
    }

    async fn release_claims(&self, held: &[Held]) -> Result<u64> {
        self.surreal_release_claims(held).await
    }

    async fn count_pending_webhooks(&self) -> Result<u64> {
        self.surreal_count_pending_webhooks().await
    }

    async fn items_pending_webhook(&self) -> Result<Vec<PendingWebhook>> {
        self.surreal_items_pending_webhook().await
    }

    async fn claim_pending_webhooks(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingWebhook>> {
        self.surreal_claim_pending_webhooks(holder, target, mode, ttl, limit)
            .await
    }

    async fn renew_webhook_claims(
        &self, holder: &str, items: &[PendingWebhook], ttl: Duration,
    ) -> Result<Vec<bool>> {
        self.surreal_renew_webhook_claims(holder, items, ttl).await
    }

    async fn release_webhook_claim(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        self.surreal_release_webhook_claim(task_id, item, holder)
            .await
    }

    async fn mark_webhook_delivered(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        self.surreal_mark_webhook_delivered(task_id, item, holder)
            .await
    }

    async fn set_item_retries(
        &self, task_id: &str, item: usize, retries: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_set_item_retries(task_id, item, retries, fence)
            .await
    }

    async fn set_item_content_hash(
        &self, task_id: &str, item: usize, content_hash: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_set_item_content_hash(task_id, item, content_hash, fence)
            .await
    }

    async fn set_item_stopped_by(
        &self, task_id: &str, item: usize, model: Option<&str>, fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_set_item_stopped_by(task_id, item, model, fence)
            .await
    }

    async fn set_item_pipeline_revision(
        &self, task_id: &str, item: usize, revision: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_set_item_pipeline_revision(task_id, item, revision, fence)
            .await
    }

    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        self.surreal_purge_finished_before(cutoff_unix_secs).await
    }

    async fn cache_lookup(
        &self, content_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<ModelOutput>> {
        self.surreal_cache_lookup(content_hash, model, revision, fresh_after)
            .await
    }

    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, revision: &str,
        output: &ModelOutput, fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_cache_store(task_id, content_hash, model, revision, output, fence)
            .await
    }

    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<String>> {
        self.surreal_url_cache_lookup(url_hash, model, revision, fresh_after)
            .await
    }

    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, revision: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        self.surreal_url_cache_store(task_id, url_hash, model, revision, content_hash, fence)
            .await
    }

    async fn purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        self.surreal_purge_cache_before(cutoff_unix_secs).await
    }

    async fn auth_key(&self) -> Result<Option<SharedKey>> {
        self.surreal_auth_key().await
    }

    async fn publish_auth_key(&self, public_key: &str, node: &str) -> Result<SharedKey> {
        self.surreal_publish_auth_key(public_key, node).await
    }

    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<()> {
        self.surreal_replace_auth_key(public_key, node).await
    }

    async fn add_revocation(&self, revocation: &Revocation) -> Result<()> {
        self.surreal_add_revocation(revocation).await
    }

    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool> {
        self.surreal_remove_revocation(revocation).await
    }

    async fn revocations(&self) -> Result<Vec<Revocation>> {
        self.surreal_revocations().await
    }

    async fn blocklist_create(&self, list: &str) -> Result<ListHeader> {
        self.surreal_blocklist_create(list).await
    }

    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>> {
        self.surreal_blocklist_header(list).await
    }

    async fn blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion> {
        self.surreal_blocklist_apply(list, adds, removes, actor)
            .await
    }

    async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(ListVersion, Vec<String>)> {
        self.surreal_blocklist_remove_reference(list, reference, actor)
            .await
    }

    async fn blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>> {
        self.surreal_blocklist_changes(list, after, limit).await
    }

    async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>> {
        self.surreal_blocklist_page(list, after_hash, limit).await
    }

    async fn blocklist_get(&self, list: &str, hash: &str) -> Result<Option<BlockedHash>> {
        self.surreal_blocklist_get(list, hash).await
    }
}
