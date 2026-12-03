use std::time::Duration;

use async_trait::async_trait;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

use apollo_config::SqliteConfig;
use apollo_domain::{
    BlockedHash, BlocklistChange, ItemState, ListHeader, ModelOutput, ModelResult, Revocation,
    Sample, Task, TaskError, TaskState,
};

use crate::error::Result;
use crate::{
    ClaimMode, Claimable, DeletedTask, Delivery, Fence, Held, Lease, ListVersion, PendingWebhook,
    Renewal, SharedKey, Storage, TaskCursor, TaskPage, TaskQuery,
};

/// SQLite-backed [`Storage`].
pub struct SqliteStorage {
    pub(super) pool: SqlitePool,
}

impl SqliteStorage {
    /// Open (creating if missing) and configure the pool from `[database.sqlite]`.
    pub async fn connect(cfg: &SqliteConfig) -> Result<Self> {
        // With WAL, `synchronous = NORMAL` is the recommended setting: commits
        // skip the per-transaction fsync, the database stays consistent after a
        // crash or power loss, and at worst the last few transactions (frame
        // checkpoints, which resume simply redoes) are lost. Without WAL keep
        // FULL.
        let (journal, synchronous) = if cfg.wal {
            (SqliteJournalMode::Wal, SqliteSynchronous::Normal)
        } else {
            (SqliteJournalMode::Delete, SqliteSynchronous::Full)
        };
        let opts = SqliteConnectOptions::new()
            .filename(&cfg.path)
            .create_if_missing(true)
            .journal_mode(journal)
            .synchronous(synchronous)
            .busy_timeout(Duration::from_millis(cfg.busy_timeout as u64))
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(cfg.max_connections.max(1))
            .connect_with(opts)
            .await?;
        Ok(Self { pool })
    }
}

// Each call goes to the part in the sibling file of its concern. The parts'
// names differ from the trait's, so a missing part doesn't compile instead of
// calling itself.
#[async_trait]
impl Storage for SqliteStorage {
    async fn migrate(&self) -> Result<()> {
        self.sqlite_migrate().await
    }

    async fn create_task(
        &self, task: &Task, lease: Option<&Lease<'_>>, pin: Option<&str>,
    ) -> Result<()> {
        self.sqlite_create_task(task, lease, pin).await
    }

    async fn get_task(&self, id: &str) -> Result<Option<Task>> {
        self.load_task(id).await
    }

    async fn set_task_state(&self, id: &str, state: TaskState, fence: Fence<'_>) -> Result<bool> {
        self.sqlite_set_task_state(id, state, fence).await
    }

    async fn cancel_task_if_active(&self, id: &str) -> Result<bool> {
        self.sqlite_cancel_task_if_active(id).await
    }

    async fn find_task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<String>> {
        self.sqlite_find_task_by_request(owner, request_id).await
    }

    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
        self.sqlite_list_tasks(query).await
    }

    async fn set_item_state(
        &self, task_id: &str, item: usize, state: ItemState, error: Option<&TaskError>,
        fence: Fence<'_>, delivery: Delivery<'_>,
    ) -> Result<bool> {
        self.sqlite_set_item_state(task_id, item, state, error, fence, delivery)
            .await
    }

    async fn set_item_failed(
        &self, task_id: &str, item: usize, error: &TaskError, models: &[String], fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool> {
        self.sqlite_set_item_failed(task_id, item, error, models, fence, delivery)
            .await
    }

    async fn upsert_model_result(
        &self, task_id: &str, item: usize, label: &str, result: &ModelResult, fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_upsert_model_result(task_id, item, label, result, fence)
            .await
    }

    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>> {
        self.sqlite_delete_task(id).await
    }

    async fn append_samples(
        &self, task_id: &str, item: usize, label: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_append_samples(task_id, item, label, samples, fence)
            .await
    }

    async fn load_samples(&self, task_id: &str, item: usize, label: &str) -> Result<Vec<Sample>> {
        self.sqlite_load_samples(task_id, item, label).await
    }

    async fn set_steps_completed(
        &self, task_id: &str, item: usize, label: &str, steps: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_set_steps_completed(task_id, item, label, steps, fence)
            .await
    }

    async fn steps_completed(&self, task_id: &str, item: usize, label: &str) -> Result<u32> {
        self.sqlite_steps_completed(task_id, item, label).await
    }

    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>> {
        self.sqlite_count_tasks_by_state().await
    }

    async fn load_incomplete_tasks(&self) -> Result<Vec<Task>> {
        self.sqlite_load_incomplete_tasks().await
    }

    async fn increment_attempts(&self, id: &str) -> Result<u32> {
        self.sqlite_increment_attempts(id).await
    }

    fn shared(&self) -> bool {
        false
    }

    async fn claimable_tasks(
        &self, mode: ClaimMode, node: &str, skip: &[String], grace: Duration,
        after: Option<&TaskCursor>, limit: usize,
    ) -> Result<Vec<Claimable>> {
        self.sqlite_claimable_tasks(mode, node, skip, grace, after, limit)
            .await
    }

    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<u32>> {
        self.sqlite_claim_task(id, lease, mode, grace).await
    }

    async fn renew_claims(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewal>> {
        self.sqlite_renew_claims(held, ttl).await
    }

    async fn release_claims(&self, held: &[Held]) -> Result<u64> {
        self.sqlite_release_claims(held).await
    }

    async fn items_pending_webhook(&self) -> Result<Vec<PendingWebhook>> {
        self.sqlite_items_pending_webhook().await
    }

    async fn claim_pending_webhooks(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingWebhook>> {
        self.sqlite_claim_pending_webhooks(holder, target, mode, ttl, limit)
            .await
    }

    async fn renew_webhook_claims(
        &self, holder: &str, items: &[PendingWebhook], ttl: Duration,
    ) -> Result<Vec<bool>> {
        self.sqlite_renew_webhook_claims(holder, items, ttl).await
    }

    async fn release_webhook_claim(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        self.sqlite_release_webhook_claim(task_id, item, holder)
            .await
    }

    async fn mark_webhook_delivered(
        &self, task_id: &str, item: usize, holder: &str,
    ) -> Result<bool> {
        self.sqlite_mark_webhook_delivered(task_id, item, holder)
            .await
    }

    async fn set_item_retries(
        &self, task_id: &str, item: usize, retries: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_set_item_retries(task_id, item, retries, fence)
            .await
    }

    async fn set_item_content_hash(
        &self, task_id: &str, item: usize, content_hash: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_set_item_content_hash(task_id, item, content_hash, fence)
            .await
    }

    async fn set_item_stopped_by(
        &self, task_id: &str, item: usize, model: Option<&str>, fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_set_item_stopped_by(task_id, item, model, fence)
            .await
    }

    async fn set_item_pipeline_revision(
        &self, task_id: &str, item: usize, revision: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_set_item_pipeline_revision(task_id, item, revision, fence)
            .await
    }

    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        self.sqlite_purge_finished_before(cutoff_unix_secs).await
    }

    async fn cache_lookup(
        &self, content_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<ModelOutput>> {
        self.sqlite_cache_lookup(content_hash, model, revision, fresh_after)
            .await
    }

    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, revision: &str,
        output: &ModelOutput, fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_cache_store(task_id, content_hash, model, revision, output, fence)
            .await
    }

    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<String>> {
        self.sqlite_url_cache_lookup(url_hash, model, revision, fresh_after)
            .await
    }

    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, revision: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        self.sqlite_url_cache_store(task_id, url_hash, model, revision, content_hash, fence)
            .await
    }

    async fn purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        self.sqlite_purge_cache_before(cutoff_unix_secs).await
    }

    async fn auth_key(&self) -> Result<Option<SharedKey>> {
        self.sqlite_auth_key().await
    }

    async fn publish_auth_key(&self, public_key: &str, node: &str) -> Result<SharedKey> {
        self.sqlite_publish_auth_key(public_key, node).await
    }

    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<()> {
        self.sqlite_replace_auth_key(public_key, node).await
    }

    async fn add_revocation(&self, revocation: &Revocation) -> Result<()> {
        self.sqlite_add_revocation(revocation).await
    }

    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool> {
        self.sqlite_remove_revocation(revocation).await
    }

    async fn revocations(&self) -> Result<Vec<Revocation>> {
        self.sqlite_revocations().await
    }

    async fn blocklist_create(&self, list: &str) -> Result<ListHeader> {
        self.sqlite_blocklist_create(list).await
    }

    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>> {
        self.sqlite_blocklist_header(list).await
    }

    async fn blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion> {
        self.sqlite_blocklist_apply(list, adds, removes, actor)
            .await
    }

    async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(ListVersion, Vec<String>)> {
        self.sqlite_blocklist_remove_reference(list, reference, actor)
            .await
    }

    async fn blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>> {
        self.sqlite_blocklist_changes(list, after, limit).await
    }

    async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>> {
        self.sqlite_blocklist_page(list, after_hash, limit).await
    }

    async fn blocklist_get(&self, list: &str, hash: &str) -> Result<Option<BlockedHash>> {
        self.sqlite_blocklist_get(list, hash).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime};

    use apollo_config::SqliteConfig;
    use apollo_domain::{
        Classification, Input, Item, ItemState, ModelOutput, ModelResult, ModelState, Prediction,
        Sample, SystemTimeExt, Task, TaskState, Url,
    };

    use super::SqliteStorage;
    use crate::{ClaimMode, Delivery, Fence, PendingWebhook, Storage};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_cfg() -> SqliteConfig {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let mut p = std::env::temp_dir();
        p.push(format!(
            "apollo-storage-test-{}-{}.db",
            std::process::id(),
            n
        ));
        SqliteConfig {
            path: p.to_string_lossy().into_owned(),
            wal: true,
            busy_timeout: 5000,
            max_connections: 1,
        }
    }

    fn cleanup(cfg: &SqliteConfig) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", cfg.path, suffix));
        }
    }

    fn sample_task() -> Task {
        let item = Item {
            input: Input::Image(Url {
                main: "http://x/a.jpg".into(),
                fallback: Some("http://y/a.jpg".into()),
            }),
            models: vec!["general".into(), "nsfw".into()],
            pipeline: None,
            state: ItemState::Queued,
            results: BTreeMap::new(),
            error: None,
            retries: 0,
            content_hash: None,
            stopped_by: None,
            pipeline_revision: None,
        };
        Task::new("task-1", vec![item], None)
    }

    #[tokio::test]
    async fn lifecycle_and_resume() {
        let cfg = temp_cfg();
        let store = SqliteStorage::connect(&cfg).await.unwrap();
        store.migrate().await.unwrap();
        store.migrate().await.unwrap(); // idempotent

        store.create_task(&sample_task(), None, None).await.unwrap();

        // Round-trips; unstarted models read back as queued; fallback survived.
        let t = store.get_task("task-1").await.unwrap().unwrap();
        assert_eq!(t.state, TaskState::Queued);
        assert_eq!(t.items.len(), 1);
        assert_eq!(t.items[0].results.len(), 2);
        assert_eq!(t.items[0].results["general"].state, ModelState::Queued);
        match &t.items[0].input {
            Input::Image(u) => assert_eq!(u.fallback.as_deref(), Some("http://y/a.jpg")),
            other => panic!("unexpected input: {other:?}"),
        }

        // A completed result with output.
        let out = ModelOutput::Classification(Classification::new(vec![Prediction::new(
            7, "seven", 0.99,
        )]));
        store
            .upsert_model_result(
                "task-1",
                0,
                "general",
                &ModelResult::done(out),
                Fence::Unchecked,
            )
            .await
            .unwrap();
        let t = store.get_task("task-1").await.unwrap().unwrap();
        assert_eq!(t.items[0].results["general"].state, ModelState::Done);
        assert!(t.items[0].results["general"].output.is_some());

        // Frame checkpoint + steps marker.
        store
            .set_steps_completed("task-1", 0, "nsfw", 1, Fence::Unchecked)
            .await
            .unwrap();
        store
            .append_samples(
                "task-1",
                0,
                "nsfw",
                &[Sample::frame(
                    0,
                    1.5,
                    Classification::new(vec![Prediction::new(0, "normal", 0.8)]),
                )],
                Fence::Unchecked,
            )
            .await
            .unwrap();
        let samples = store.load_samples("task-1", 0, "nsfw").await.unwrap();
        assert_eq!(samples.len(), 1);
        assert_eq!((samples[0].start, samples[0].end()), (1.5, 1.5));
        assert_eq!(store.steps_completed("task-1", 0, "nsfw").await.unwrap(), 1);

        // Resume sees the in-flight task; attempts increment.
        store
            .set_task_state("task-1", TaskState::Processing, Fence::Unchecked)
            .await
            .unwrap();
        assert_eq!(store.load_incomplete_tasks().await.unwrap().len(), 1);
        assert_eq!(store.increment_attempts("task-1").await.unwrap(), 1);
        assert_eq!(store.increment_attempts("task-1").await.unwrap(), 2);

        // Webhook delivery bookkeeping.
        let claim = Delivery::Claim {
            holder: "n/p",
            target: "t://x",
            ttl: Duration::from_secs(30),
        };
        store
            .set_item_state(
                "task-1",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                claim,
            )
            .await
            .unwrap();
        assert_eq!(store.items_pending_webhook().await.unwrap().len(), 1);
        assert!(
            store
                .mark_webhook_delivered("task-1", 0, "n/p")
                .await
                .unwrap()
        );
        assert!(store.items_pending_webhook().await.unwrap().is_empty());

        // Retention purges finished tasks (and cascades).
        store
            .set_task_state("task-1", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap();
        assert_eq!(
            store
                .purge_finished_before(SystemTime::now().unix_secs() + 10)
                .await
                .unwrap(),
            1
        );
        assert!(store.get_task("task-1").await.unwrap().is_none());

        cleanup(&cfg);
    }

    #[tokio::test]
    async fn new_columns_are_added_to_existing_databases() {
        let cfg = temp_cfg();
        // A database created before the `owner` column existed.
        {
            let store = SqliteStorage::connect(&cfg).await.unwrap();
            sqlx::query(
                "CREATE TABLE tasks (id TEXT PRIMARY KEY, state TEXT NOT NULL,
                 attempts INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL)",
            )
            .execute(&store.pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO tasks VALUES ('old', 'completed', 0, 1, 1)")
                .execute(&store.pool)
                .await
                .unwrap();
            // And items from before delivery claims, one finished and pending.
            sqlx::query(
                "CREATE TABLE items (task_id TEXT NOT NULL, idx INTEGER NOT NULL,
                 input_json TEXT NOT NULL, models_json TEXT NOT NULL, pipeline TEXT,
                 state TEXT NOT NULL, error TEXT,
                 webhook_delivered INTEGER NOT NULL DEFAULT 0,
                 retries INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (task_id, idx))",
            )
            .execute(&store.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO items VALUES ('old', 0, '{\"Text\":\"x\"}', '[\"m\"]', NULL, 'completed',
                 NULL, 0, 0)",
            )
            .execute(&store.pool)
            .await
            .unwrap();
            // And a result from before triggers were stored.
            sqlx::query(
                "CREATE TABLE model_results (task_id TEXT NOT NULL, item_idx INTEGER NOT NULL,
                 label TEXT NOT NULL, state TEXT NOT NULL, output_json TEXT, error TEXT,
                 steps_completed INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (task_id, item_idx, label))",
            )
            .execute(&store.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO model_results (task_id, item_idx, label, state, output_json)
                 VALUES ('old', 0, 'm', 'done', '{\"Classification\":{\"predictions\":[]}}')",
            )
            .execute(&store.pool)
            .await
            .unwrap();
        }
        let store = SqliteStorage::connect(&cfg).await.unwrap();
        store.migrate().await.unwrap();
        store.migrate().await.unwrap(); // still idempotent
        let old = store.get_task("old").await.unwrap().unwrap();
        assert_eq!(old.owner, None);
        assert!(old.metadata.is_empty());
        assert_eq!((old.request_id, old.finished_at), (None, None));
        // Nothing fired or stopped it, as far as anyone knows.
        let r = &old.items[0].results["m"];
        assert_eq!(r.state, ModelState::Done);
        assert!(r.triggered_labels.is_empty() && !r.low_quality);
        assert_eq!(old.items[0].stopped_by, None);
        // Nor which config it was given under.
        assert_eq!(r.config_revision, None);
        assert_eq!(old.items[0].pipeline_revision, None);
        // Its pending event is for any receiver, and nobody's to deliver.
        let ttl = Duration::from_secs(30);
        let claimed = store
            .claim_pending_webhooks("n/p", Some("t://x"), ClaimMode::Open, ttl, 1000)
            .await
            .unwrap();
        assert_eq!(
            claimed,
            [PendingWebhook {
                task_id: "old".into(),
                item_index: 0
            }]
        );

        let mut t = sample_task();
        t.owner = Some("alice".into());
        store.create_task(&t, None, None).await.unwrap();
        let t = store.get_task("task-1").await.unwrap().unwrap();
        assert_eq!(t.owner.as_deref(), Some("alice"));
        cleanup(&cfg);
    }

    #[tokio::test]
    async fn blocklist_tombstones_lose_their_reference_and_references_are_indexed() {
        let cfg = temp_cfg();
        let (gone, kept) = ("a".repeat(64), "b".repeat(64));
        // Blocklist tables from before the reference index, with a
        // tombstone that kept its reference.
        {
            let store = SqliteStorage::connect(&cfg).await.unwrap();
            sqlx::query(
                "CREATE TABLE pdq_entry (list TEXT NOT NULL, hash TEXT NOT NULL,
                 category INTEGER NOT NULL, reference TEXT, removed INTEGER NOT NULL DEFAULT 0,
                 version INTEGER NOT NULL, updated_by TEXT, updated_at INTEGER NOT NULL,
                 PRIMARY KEY (list, hash))",
            )
            .execute(&store.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO pdq_entry VALUES ('bl', ?, 1, 'case-1', 1, 2, 'admin', 0),
                 ('bl', ?, 1, 'case-1', 0, 1, 'admin', 0)",
            )
            .bind(&gone)
            .bind(&kept)
            .execute(&store.pool)
            .await
            .unwrap();
        }
        let store = SqliteStorage::connect(&cfg).await.unwrap();
        store.migrate().await.unwrap();
        store.migrate().await.unwrap(); // still idempotent
        let indexed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_pdq_entry_reference'",
        )
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(indexed, 1);
        let rows: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT hash, reference FROM pdq_entry ORDER BY hash")
                .fetch_all(&store.pool)
                .await
                .unwrap();
        assert_eq!(rows, [(gone, None), (kept.clone(), Some("case-1".into()))]);
        // Once: with the index there, later starts leave the table alone.
        sqlx::query("UPDATE pdq_entry SET removed = 1")
            .execute(&store.pool)
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let kept_reference: Option<String> =
            sqlx::query_scalar("SELECT reference FROM pdq_entry WHERE hash = ?")
                .bind(&kept)
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(kept_reference.as_deref(), Some("case-1"));
        // Removal by reference reads the index.
        let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "EXPLAIN QUERY PLAN SELECT hash FROM pdq_entry
             WHERE list = 'bl' AND reference = 'case-1' AND removed = 0",
        )
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert!(
            plan.iter().any(|r| r.3.contains("idx_pdq_entry_reference")),
            "{plan:?}"
        );
        cleanup(&cfg);
    }

    #[tokio::test]
    async fn cancel_only_applies_to_active_tasks() {
        let cfg = temp_cfg();
        let store = SqliteStorage::connect(&cfg).await.unwrap();
        store.migrate().await.unwrap();
        store.create_task(&sample_task(), None, None).await.unwrap();

        assert!(store.cancel_task_if_active("task-1").await.unwrap());
        let t = store.get_task("task-1").await.unwrap().unwrap();
        assert_eq!(t.state, TaskState::Cancelled);

        // A finished task is never flipped to cancelled.
        let mut done = sample_task();
        done.id = "task-2".into();
        store.create_task(&done, None, None).await.unwrap();
        assert!(
            store
                .set_task_state("task-2", TaskState::Completed, Fence::Unchecked)
                .await
                .unwrap()
        );
        assert!(!store.cancel_task_if_active("task-2").await.unwrap());
        let t = store.get_task("task-2").await.unwrap().unwrap();
        assert_eq!(t.state, TaskState::Completed);
        assert!(!store.cancel_task_if_active("missing").await.unwrap());
        // Nor is a cancelled one finished otherwise.
        assert!(
            !store
                .set_task_state("task-1", TaskState::Completed, Fence::Unchecked)
                .await
                .unwrap()
        );
        let t = store.get_task("task-1").await.unwrap().unwrap();
        assert_eq!(t.state, TaskState::Cancelled);

        cleanup(&cfg);
    }

    #[tokio::test]
    async fn only_a_claim_never_handed_back_counts_an_attempt() {
        let cfg = temp_cfg();
        let store = SqliteStorage::connect(&cfg).await.unwrap();
        store.migrate().await.unwrap();
        let lease = |token| crate::Lease {
            token,
            node: "n",
            process: "p",
            ttl: std::time::Duration::from_secs(60),
        };
        store
            .create_task(&sample_task(), Some(&lease("first")), None)
            .await
            .unwrap();
        let claim = |token| {
            let store = &store;
            async move {
                store
                    .claim_task(
                        "task-1",
                        &lease(token),
                        crate::ClaimMode::Force,
                        std::time::Duration::ZERO,
                    )
                    .await
                    .unwrap()
            }
        };

        // The first run crashed: its claim was never handed back.
        assert_eq!(claim("second").await, Some(1));
        // A graceful stop hands it back: the next claim counts nothing.
        let held = crate::Held {
            task_id: "task-1".into(),
            token: "second".into(),
        };
        assert_eq!(store.release_claims(&[held]).await.unwrap(), 1);
        assert_eq!(claim("third").await, Some(1));

        // A finished task isn't claimed.
        store
            .set_task_state("task-1", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap();
        assert_eq!(claim("fourth").await, None);

        cleanup(&cfg);
    }

    #[tokio::test]
    async fn cache_purge_drops_only_stale_entries() {
        let cfg = temp_cfg();
        let store = SqliteStorage::connect(&cfg).await.unwrap();
        store.migrate().await.unwrap();
        let out = ModelOutput::Classification(Classification::default());
        store
            .cache_store("t", "h", "m", "main", &out, Fence::Unchecked)
            .await
            .unwrap();
        store
            .url_cache_store("t", "u", "m", "main", "h", Fence::Unchecked)
            .await
            .unwrap();

        // Nothing is older than an hour ago.
        assert_eq!(
            store
                .purge_cache_before(SystemTime::now().unix_secs() - 3600)
                .await
                .unwrap(),
            0
        );
        assert!(
            store
                .cache_lookup("h", "m", "main", 0)
                .await
                .unwrap()
                .is_some()
        );

        assert_eq!(
            store
                .purge_cache_before(SystemTime::now().unix_secs() + 10)
                .await
                .unwrap(),
            2
        );
        assert!(
            store
                .cache_lookup("h", "m", "main", 0)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .url_cache_lookup("u", "m", "main", 0)
                .await
                .unwrap()
                .is_none()
        );

        cleanup(&cfg);
    }
}
