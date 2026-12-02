//! SQLite backend (sqlx). Implements [`crate::Storage`].
//!
//! Schema: `tasks` 1—N `items` 1—N `model_results` 1—N `frames`, with
//! `ON DELETE CASCADE` so retention is a single delete from `tasks`. The full set
//! of requested models lives in `items.models_json`; `model_results` rows hold
//! per-model progress and are overlaid onto a queued baseline when reconstructing
//! a task, so a model that hasn't started yet still reads back as `Queued`.

use std::time::Duration;

use async_trait::async_trait;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

use apollo_config::SqliteConfig;
use apollo_domain::{
    BlockedHash, BlocklistChange, Classification, Item, ItemState, ListHeader, ModelOutput,
    ModelResult, ModelState, Revocation, Sample, Task, TaskError, TaskState,
};

use crate::error::StorageError;
use crate::now;
use crate::resume::PendingWebhook;
use crate::{
    ClaimMode, Claimable, DeletedTask, Delivery, Fence, Held, Lease, ListVersion, Renewal,
    SharedKey, Storage, TaskCursor, TaskPage, TaskQuery,
};

type Result<T> = std::result::Result<T, StorageError>;

/// A value bound into a dynamically built query.
enum Bind {
    Text(Option<String>),
    Int(i64),
}

/// Now on the database's clock, in milliseconds (lease times never come from
/// the host).
macro_rules! now_ms {
    () => {
        "CAST(unixepoch('subsec') * 1000 AS INTEGER)"
    };
}

/// A runner's fence on an item row: no fence, or its task's claim is the
/// token. Binds: the token, the task id, the token.
const ITEM_FENCE: &str =
    "(? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE tasks.id = ? AND tasks.claim = ?))";

/// Which tasks a claim may take: unfinished ones, and cancelled ones with
/// unfinished items. Prefix it with the task table's alias-free columns.
const CLAIMABLE_STATE: &str = "(state IN ('queued', 'processing')
     OR (state = 'cancelled' AND EXISTS (SELECT 1 FROM items
         WHERE items.task_id = tasks.id AND items.state IN ('queued', 'processing', 'retrying'))))";

/// The finished-webhook columns a finishing write sets. Binds: delivered,
/// target, holder, holder, ttl (ms).
const DELIVERY_SET: &str = concat!(
    "webhook_delivered = ?, webhook_target = ?, webhook_claim = ?,
     webhook_claim_until = CASE WHEN ? IS NULL THEN NULL ELSE ",
    now_ms!(),
    " + ? END"
);

/// The delivery-claim condition for `mode`, on an item.
fn delivery_clause(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "1 = 1",
        ClaimMode::Open => "webhook_claim IS NULL",
        ClaimMode::Expired => concat!(
            "(webhook_claim IS NULL OR webhook_claim_until < ",
            now_ms!(),
            ")"
        ),
    }
}

/// The lease condition for `mode`.
fn lease_clause(mode: ClaimMode) -> &'static str {
    match mode {
        ClaimMode::Force => "1 = 1",
        ClaimMode::Open => "claim IS NULL",
        ClaimMode::Expired => concat!(
            "(claim IS NULL OR (lease_until IS NOT NULL AND lease_until < ",
            now_ms!(),
            "))"
        ),
    }
}

/// Pinned to another node, and that node's lease ended less than the grace
/// ago: not claimable, unless it's cancelled (finishing it reads no input).
/// Binds: this node, the grace in ms.
const PIN_CLAUSE: &str = concat!(
    "(state = 'cancelled' OR pin IS NULL OR pin = ? OR (lease_until IS NOT NULL AND lease_until < ",
    now_ms!(),
    " - ?))"
);

/// What [`Claimable`] reports beyond the row. Binds: this node (twice), the
/// grace in ms.
const CLAIMABLE_FIELDS: &str = concat!(
    "id, state, created_at,
     CASE WHEN state != 'cancelled' AND pin IS NOT NULL AND pin != ? THEN pin END AS abandoned_pin,
     COALESCE(pin = ?, 0) AS pinned_here,
     ((claim IS NULL AND lease_until IS NULL)
        OR (lease_until IS NOT NULL AND lease_until < ",
    now_ms!(),
    " - ?)) AS stale"
);

const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS tasks (
        id          TEXT PRIMARY KEY,
        state       TEXT NOT NULL,
        attempts    INTEGER NOT NULL DEFAULT 0,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS items (
        task_id           TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        idx               INTEGER NOT NULL,
        input_json        TEXT NOT NULL,
        models_json       TEXT NOT NULL,
        pipeline          TEXT,
        state             TEXT NOT NULL,
        error             TEXT,
        webhook_delivered INTEGER NOT NULL DEFAULT 0,
        retries           INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (task_id, idx)
    )",
    "CREATE TABLE IF NOT EXISTS model_results (
        task_id         TEXT NOT NULL,
        item_idx        INTEGER NOT NULL,
        label           TEXT NOT NULL,
        state           TEXT NOT NULL,
        output_json     TEXT,
        error           TEXT,
        steps_completed INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (task_id, item_idx, label),
        FOREIGN KEY (task_id, item_idx) REFERENCES items(task_id, idx) ON DELETE CASCADE
    )",
    "CREATE TABLE IF NOT EXISTS frames (
        task_id     TEXT NOT NULL,
        item_idx    INTEGER NOT NULL,
        label       TEXT NOT NULL,
        frame_index INTEGER NOT NULL,
        timestamp   REAL NOT NULL,
        class_json  TEXT NOT NULL,
        PRIMARY KEY (task_id, item_idx, label, frame_index),
        FOREIGN KEY (task_id, item_idx, label)
            REFERENCES model_results(task_id, item_idx, label) ON DELETE CASCADE
    )",
    "CREATE INDEX IF NOT EXISTS idx_tasks_state ON tasks(state)",
    "CREATE TABLE IF NOT EXISTS cache (
        content_hash TEXT NOT NULL,
        model        TEXT NOT NULL,
        revision     TEXT NOT NULL,
        output_json  TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        PRIMARY KEY (content_hash, model, revision)
    )",
    "CREATE TABLE IF NOT EXISTS url_cache (
        url_hash     TEXT NOT NULL,
        model        TEXT NOT NULL,
        revision     TEXT NOT NULL,
        content_hash TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        PRIMARY KEY (url_hash, model, revision)
    )",
    // Shared auth (used only where instances share the database, which
    // SQLite never is): the public key, and token revocations.
    "CREATE TABLE IF NOT EXISTS auth_key (
        slot       TEXT PRIMARY KEY CHECK (slot = 'current'),
        public_key TEXT NOT NULL,
        created_by TEXT,
        created_at INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS revocations (
        kind       TEXT NOT NULL CHECK (kind IN ('id', 'subject')),
        value      TEXT NOT NULL,
        revoked_at INTEGER NOT NULL,
        PRIMARY KEY (kind, value)
    )",
    // PDQ blocklists: a header per list, and an entry per (list, hash),
    // stamped with the list version that last changed it (`removed` entries
    // are tombstones, without a reference).
    "CREATE TABLE IF NOT EXISTS pdq_list (
        list           TEXT PRIMARY KEY,
        version        INTEGER NOT NULL,
        epoch          TEXT NOT NULL,
        count          INTEGER NOT NULL,
        purged_version INTEGER NOT NULL DEFAULT 0,
        created_at     INTEGER NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS pdq_entry (
        list       TEXT NOT NULL,
        hash       TEXT NOT NULL,
        category   INTEGER NOT NULL,
        reference  TEXT,
        removed    INTEGER NOT NULL DEFAULT 0,
        version    INTEGER NOT NULL,
        updated_by TEXT,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (list, hash)
    )",
    "CREATE INDEX IF NOT EXISTS idx_pdq_entry_version ON pdq_entry(list, version, hash)",
];

/// A blocklist entry row of the stored shape (rows written by hand may not
/// be): a lowercase PDQ hash, a `u32` category, an integer version.
const PDQ_ENTRY_VALID: &str = "typeof(hash) = 'text' AND length(hash) = 64
    AND hash NOT GLOB '*[^0-9a-f]*'
    AND typeof(category) = 'integer' AND category BETWEEN 0 AND 4294967295
    AND typeof(version) = 'integer' AND removed IN (0, 1)
    AND (reference IS NULL OR typeof(reference) = 'text')";

/// SQLite-backed [`Storage`].
pub struct SqliteStorage {
    pool: SqlitePool,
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

    async fn touch(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE tasks SET updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Shared reconstruction used by `get_task` and `load_incomplete_tasks`.
    /// One read transaction, so it is the task as it was at one moment: never
    /// half of one deleted meanwhile.
    async fn load_task(&self, id: &str) -> Result<Option<Task>> {
        let mut tx = self.pool.begin().await?;
        let Some(trow) = sqlx::query(
            "SELECT state, owner, metadata_json, request_id, created_at, updated_at, finished_at
             FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        let state = trow.try_get::<String, _>("state")?.parse::<TaskState>()?;
        let owner: Option<String> = trow.try_get("owner")?;
        let metadata_json: Option<String> = trow.try_get("metadata_json")?;
        let metadata = match metadata_json {
            Some(j) => serde_json::from_str(&j)?,
            None => Default::default(),
        };

        let irows = sqlx::query(
            "SELECT idx, input_json, models_json, pipeline, state, error, retries, content_hash,
                    stopped_by, pipeline_revision
             FROM items WHERE task_id = ? ORDER BY idx",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;

        let mut items = Vec::with_capacity(irows.len());
        for ir in irows {
            let idx: i64 = ir.try_get("idx")?;
            let input_json: String = ir.try_get("input_json")?;
            let models_json: String = ir.try_get("models_json")?;
            let ipipeline: Option<String> = ir.try_get("pipeline")?;
            let istate = ir.try_get::<String, _>("state")?.parse::<ItemState>()?;
            let ierror: Option<String> = ir.try_get("error")?;
            let iretries: i64 = ir.try_get("retries")?;
            let icontent_hash: Option<String> = ir.try_get("content_hash")?;
            let istopped_by: Option<String> = ir.try_get("stopped_by")?;
            let ipipeline_revision: Option<String> = ir.try_get("pipeline_revision")?;

            let input = serde_json::from_str(&input_json)?;
            let models: Vec<String> = serde_json::from_str(&models_json)?;

            // Baseline: every requested model is queued; overlay stored progress.
            let mut results = std::collections::BTreeMap::new();
            for label in &models {
                results.insert(label.clone(), ModelResult::queued());
            }
            let mrows = sqlx::query(
                "SELECT label, state, output_json, error, triggered_labels, low_quality,
                        config_revision
                 FROM model_results WHERE task_id = ? AND item_idx = ?",
            )
            .bind(id)
            .bind(idx)
            .fetch_all(&mut *tx)
            .await?;
            for mr in mrows {
                let label: String = mr.try_get("label")?;
                let mstate = mr.try_get::<String, _>("state")?.parse::<ModelState>()?;
                let output_json: Option<String> = mr.try_get("output_json")?;
                let merror: Option<String> = mr.try_get("error")?;
                let triggered: Option<String> = mr.try_get("triggered_labels")?;
                let output = match output_json {
                    Some(j) => Some(serde_json::from_str::<ModelOutput>(&j)?),
                    None => None,
                };
                results.insert(
                    label,
                    ModelResult {
                        state: mstate,
                        output,
                        error: crate::error_from_stored(merror),
                        triggered_labels: triggered_from_json(triggered)?,
                        low_quality: mr.try_get("low_quality")?,
                        config_revision: mr.try_get("config_revision")?,
                    },
                );
            }

            items.push(Item {
                input,
                models,
                pipeline: ipipeline,
                state: istate,
                results,
                error: crate::error_from_stored(ierror),
                retries: iretries as u32,
                content_hash: icontent_hash,
                stopped_by: istopped_by,
                pipeline_revision: ipipeline_revision,
            });
        }

        tx.commit().await?;
        Ok(Some(Task {
            id: id.to_string(),
            state,
            items,
            owner,
            metadata,
            request_id: trow.try_get("request_id")?,
            created_at: trow.try_get("created_at")?,
            updated_at: trow.try_get("updated_at")?,
            finished_at: trow.try_get("finished_at")?,
        }))
    }
}

/// Add `column` (with SQL type `decl`) to `table` when an older database lacks
/// it: `CREATE TABLE IF NOT EXISTS` does not extend an existing table.
async fn add_column_if_missing(
    tx: &mut sqlx::SqliteConnection,
    table: &'static str,
    column: &'static str,
    decl: &'static str,
) -> Result<()> {
    let present: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
            .bind(table)
            .bind(column)
            .fetch_one(&mut *tx)
            .await?;
    if present == 0 {
        // Built only from the `'static` names passed above, never from input.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE {table} ADD COLUMN {column} {decl}"
        )))
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// A result's `triggered_labels` column: a JSON array, `NULL` when empty.
fn triggered_to_json(labels: &[u32]) -> Result<Option<String>> {
    if labels.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string(labels)?))
}

/// The `triggered_labels` column read back (`NULL`, as for rows from before
/// it existed: none).
fn triggered_from_json(raw: Option<String>) -> Result<Vec<u32>> {
    match raw {
        Some(j) => Ok(serde_json::from_str(&j)?),
        None => Ok(Vec::new()),
    }
}

/// Bind a [`Delivery`] for [`DELIVERY_SET`].
fn bind_delivery<'q>(
    q: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    delivery: Delivery<'_>,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
    let (delivered, target, holder, ttl) = delivery.parts();
    q.bind(delivered)
        .bind(target.map(str::to_string))
        .bind(holder.map(str::to_string))
        .bind(holder.map(str::to_string))
        .bind(ttl.as_millis() as i64)
}

/// Who holds a claim, for operators: `<node>/<process>`.
fn holder(lease: &Lease<'_>) -> String {
    format!("{}/{}", lease.node, lease.process)
}

fn ttl_ms(lease: &Lease<'_>) -> i64 {
    lease.ttl.as_millis() as i64
}

#[async_trait]
impl Storage for SqliteStorage {
    async fn migrate(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for stmt in SCHEMA {
            sqlx::query(*stmt).execute(&mut *tx).await?;
        }
        // Columns added after the first release.
        for (column, decl) in [
            ("owner", "TEXT"),
            ("metadata_json", "TEXT"),
            ("request_id", "TEXT"),
            ("finished_at", "INTEGER"),
            // Leases: the claim token, who holds it, until when (ms on the
            // database clock), and the node a node-local input pins it to.
            ("claim", "TEXT"),
            ("claimed_by", "TEXT"),
            ("lease_until", "INTEGER"),
            ("pin", "TEXT"),
        ] {
            add_column_if_missing(&mut tx, "tasks", column, decl).await?;
        }
        // Finished-webhook delivery claims: the receiver it is for (`NULL` =
        // any), who delivers it, until when (ms on the database clock).
        for (column, decl) in [
            ("webhook_target", "TEXT"),
            ("webhook_claim", "TEXT"),
            ("webhook_claim_until", "INTEGER"),
            ("content_hash", "TEXT"),
            ("stopped_by", "TEXT"),
            ("pipeline_revision", "TEXT"),
        ] {
            add_column_if_missing(&mut tx, "items", column, decl).await?;
        }
        // What fired, worked out when the model ran: a JSON array of label
        // ids (`NULL` when none did), and whether a pdq model had no usable
        // hash of the input; and the model's config revision in that run.
        for (column, decl) in [
            ("triggered_labels", "TEXT"),
            ("low_quality", "INTEGER NOT NULL DEFAULT 0"),
            ("config_revision", "TEXT"),
        ] {
            add_column_if_missing(&mut tx, "model_results", column, decl).await?;
        }
        // Tombstones written before removals dropped their reference, cleared
        // once: the reference index came with that change, so a database
        // without it has not been through it. Both happen in this
        // transaction, so the index is there only once they are cleared, and
        // later starts don't read the whole table again.
        let referenced: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_pdq_entry_reference')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !referenced {
            sqlx::query(
                "UPDATE pdq_entry SET reference = NULL WHERE removed = 1 AND reference IS NOT NULL",
            )
            .execute(&mut *tx)
            .await?;
        }
        for stmt in [
            "CREATE INDEX IF NOT EXISTS idx_tasks_request ON tasks(request_id)",
            "CREATE INDEX IF NOT EXISTS idx_tasks_created ON tasks(created_at, id)",
            "CREATE INDEX IF NOT EXISTS idx_pdq_entry_reference ON pdq_entry(list, reference)",
            // URL hints by the content they point at (removed with a deleted
            // task's content).
            "CREATE INDEX IF NOT EXISTS idx_url_cache_content ON url_cache(content_hash)",
        ] {
            sqlx::query(stmt).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn create_task(
        &self,
        task: &Task,
        lease: Option<&Lease<'_>>,
        pin: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let ts = now();
        sqlx::query(concat!(
            "INSERT INTO tasks
                (id, state, attempts, created_at, updated_at, owner, metadata_json, request_id,
                 claim, claimed_by, lease_until, pin)
             VALUES (?, ?, 0, ?, ?, ?, ?, ?, ?, ?, CASE WHEN ? IS NULL THEN NULL ELSE ",
            now_ms!(),
            " + ? END, ?)"
        ))
        .bind(&task.id)
        .bind(task.state.as_str())
        .bind(ts)
        .bind(ts)
        .bind(task.owner.as_deref())
        .bind(crate::metadata_to_json(&task.metadata)?)
        .bind(task.request_id.as_deref())
        .bind(lease.map(|l| l.token))
        .bind(lease.map(holder))
        .bind(lease.map(|l| l.token))
        .bind(lease.map_or(0, ttl_ms))
        .bind(pin)
        .execute(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                StorageError::TaskExists(task.id.clone())
            }
            _ => e.into(),
        })?;

        for (idx, item) in task.items.iter().enumerate() {
            let input_json = serde_json::to_string(&item.input)?;
            let models_json = serde_json::to_string(&item.models)?;
            sqlx::query(
                "INSERT INTO items
                    (task_id, idx, input_json, models_json, pipeline, state, error, content_hash,
                     webhook_delivered)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
            )
            .bind(&task.id)
            .bind(idx as i64)
            .bind(&input_json)
            .bind(&models_json)
            .bind(item.pipeline.as_deref())
            .bind(item.state.as_str())
            .bind(crate::error_to_json(item.error.as_ref())?)
            .bind(item.content_hash.as_deref())
            .execute(&mut *tx)
            .await?;

            for (label, mr) in &item.results {
                let output_json = match &mr.output {
                    Some(o) => Some(serde_json::to_string(o)?),
                    None => None,
                };
                sqlx::query(
                    "INSERT INTO model_results
                        (task_id, item_idx, label, state, output_json, error,
                         triggered_labels, low_quality, config_revision)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&task.id)
                .bind(idx as i64)
                .bind(label)
                .bind(mr.state.as_str())
                .bind(output_json)
                .bind(crate::error_to_json(mr.error.as_ref())?)
                .bind(triggered_to_json(&mr.triggered_labels)?)
                .bind(mr.low_quality)
                .bind(mr.config_revision.as_deref())
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    async fn get_task(&self, id: &str) -> Result<Option<Task>> {
        self.load_task(id).await
    }

    async fn set_task_state(&self, id: &str, state: TaskState, fence: Fence<'_>) -> Result<bool> {
        let ts = now();
        let finished = crate::is_terminal(state).then_some(ts);
        let res = sqlx::query(
            "UPDATE tasks SET state = ?, updated_at = ?, finished_at = ?
             WHERE id = ? AND state IN ('queued', 'processing') AND (? IS NULL OR claim = ?)",
        )
        .bind(state.as_str())
        .bind(ts)
        .bind(finished)
        .bind(id)
        .bind(fence.token())
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn cancel_task_if_active(&self, id: &str) -> Result<bool> {
        let ts = now();
        let res = sqlx::query(
            "UPDATE tasks SET state = ?, updated_at = ?, finished_at = ?
             WHERE id = ? AND state IN ('queued', 'processing')",
        )
        .bind(TaskState::Cancelled.as_str())
        .bind(ts)
        .bind(ts)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn find_task_by_request(
        &self,
        owner: Option<&str>,
        request_id: &str,
    ) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM tasks WHERE request_id = ? AND owner IS ?
             ORDER BY created_at LIMIT 1",
        )
        .bind(request_id)
        .bind(owner)
        .fetch_optional(&self.pool)
        .await?)
    }

    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
        let mut sql = String::from("SELECT id, created_at FROM tasks WHERE 1 = 1");
        let mut binds: Vec<Bind> = Vec::new();
        if let Some(owner) = &query.owner {
            sql.push_str(" AND owner IS ?");
            binds.push(Bind::Text(owner.clone()));
        }
        if query.states.is_empty() {
            // Tombstones only when asked for by name.
            sql.push_str(" AND state != ?");
            binds.push(Bind::Text(Some(TaskState::Deleted.as_str().into())));
        } else {
            let marks = vec!["?"; query.states.len()].join(", ");
            sql.push_str(&format!(" AND state IN ({marks})"));
            binds.extend(
                query
                    .states
                    .iter()
                    .map(|s| Bind::Text(Some(s.as_str().into()))),
            );
        }
        if let Some(t) = query.created_after {
            sql.push_str(" AND created_at >= ?");
            binds.push(Bind::Int(t));
        }
        if let Some(t) = query.created_before {
            sql.push_str(" AND created_at < ?");
            binds.push(Bind::Int(t));
        }
        if let Some(c) = &query.after {
            sql.push_str(" AND (created_at < ? OR (created_at = ? AND id < ?))");
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Text(Some(c.id.clone())));
        }
        let limit = query.limit.max(1);
        // One extra row tells whether another page follows.
        sql.push_str(&format!(
            " ORDER BY created_at DESC, id DESC LIMIT {}",
            limit + 1
        ));

        // Assembled from fixed fragments and `?` placeholders only; every value
        // is bound.
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in binds {
            q = match b {
                Bind::Text(v) => q.bind(v),
                Bind::Int(v) => q.bind(v),
            };
        }
        let rows = q.fetch_all(&self.pool).await?;
        let more = rows.len() > limit;
        let mut page = TaskPage::default();
        let mut last = None;
        for r in rows.into_iter().take(limit) {
            let id: String = r.try_get("id")?;
            if let Some(task) = self.load_task(&id).await?
                && query.lists(task.state)
            {
                page.tasks.push(task);
            }
            last = Some(TaskCursor {
                created_at: r.try_get("created_at")?,
                id,
            });
        }
        if more {
            page.next = last;
        }
        Ok(page)
    }

    async fn set_item_state(
        &self,
        task_id: &str,
        item: usize,
        state: ItemState,
        error: Option<&TaskError>,
        fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool> {
        let finish = crate::item_terminal(state);
        let set = if finish {
            format!(", {DELIVERY_SET}")
        } else {
            String::new()
        };
        let q = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET state = ?, error = ?{set}
             WHERE task_id = ? AND idx = ? AND state IN ('queued', 'processing', 'retrying')
               AND {ITEM_FENCE}"
        )))
        .bind(state.as_str())
        .bind(crate::error_to_json(error)?);
        let q = if finish {
            bind_delivery(q, delivery)
        } else {
            q
        };
        let res = q
            .bind(task_id)
            .bind(item as i64)
            .bind(fence.token())
            .bind(task_id)
            .bind(fence.token())
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    async fn set_item_failed(
        &self,
        task_id: &str,
        item: usize,
        error: &TaskError,
        models: &[String],
        fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool> {
        let error_json = crate::error_to_json(Some(error))?;
        let mut tx = self.pool.begin().await?;
        let q = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET state = ?, error = ?, {DELIVERY_SET}
             WHERE task_id = ? AND idx = ? AND state IN ('queued', 'processing', 'retrying')
               AND {ITEM_FENCE}"
        )))
        .bind(ItemState::Failed.as_str())
        .bind(&error_json);
        let res = bind_delivery(q, delivery)
            .bind(task_id)
            .bind(item as i64)
            .bind(fence.token())
            .bind(task_id)
            .bind(fence.token())
            .execute(&mut *tx)
            .await?;
        if res.rows_affected() == 0 {
            return Ok(false); // dropping `tx` rolls it back
        }
        for label in models {
            sqlx::query(
                "INSERT INTO model_results (task_id, item_idx, label, state, output_json, error)
                 VALUES (?, ?, ?, ?, NULL, ?)
                 ON CONFLICT(task_id, item_idx, label) DO UPDATE SET
                    state = excluded.state,
                    output_json = excluded.output_json,
                    error = excluded.error,
                    triggered_labels = NULL,
                    low_quality = 0,
                    config_revision = NULL",
            )
            .bind(task_id)
            .bind(item as i64)
            .bind(label)
            .bind(ModelState::Failed.as_str())
            .bind(&error_json)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE tasks SET updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn upsert_model_result(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
        result: &ModelResult,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let output_json = match &result.output {
            Some(o) => Some(serde_json::to_string(o)?),
            None => None,
        };
        // INSERT … SELECT … WHERE, so a fenced-out write inserts nothing.
        let res = sqlx::query(
            "INSERT INTO model_results
                (task_id, item_idx, label, state, output_json, error, triggered_labels, low_quality,
                 config_revision)
             SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(task_id, item_idx, label) DO UPDATE SET
                state = excluded.state,
                output_json = excluded.output_json,
                error = excluded.error,
                triggered_labels = excluded.triggered_labels,
                low_quality = excluded.low_quality,
                config_revision = excluded.config_revision",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .bind(result.state.as_str())
        .bind(output_json)
        .bind(crate::error_to_json(result.error.as_ref())?)
        .bind(triggered_to_json(&result.triggered_labels)?)
        .bind(result.low_quality)
        .bind(result.config_revision.as_deref())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>> {
        // `BEGIN IMMEDIATE`: the write lock from the start, so nothing
        // changes the task between the reads and the writes.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM tasks WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(state) = state else {
            return Ok(None);
        };
        if state == TaskState::Deleted.as_str() {
            return Ok(Some(DeletedTask::default()));
        }
        let items: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT input_json, content_hash FROM items WHERE task_id = ?")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        // Children first: the cascades would do it, but this doesn't depend
        // on them.
        for stmt in [
            "DELETE FROM frames WHERE task_id = ?",
            "DELETE FROM model_results WHERE task_id = ?",
            "DELETE FROM items WHERE task_id = ?",
        ] {
            sqlx::query(stmt).bind(id).execute(&mut *tx).await?;
        }
        sqlx::query(
            "UPDATE tasks SET state = ?, metadata_json = NULL, claim = NULL, claimed_by = NULL,
                lease_until = NULL, pin = NULL, finished_at = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(TaskState::Deleted.as_str())
        .bind(now())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let mut hashes: Vec<&str> = items.iter().filter_map(|(_, h)| h.as_deref()).collect();
        hashes.sort_unstable();
        hashes.dedup();
        let mut cache_entries = 0;
        if !hashes.is_empty() {
            let hashes = serde_json::to_string(&hashes)?;
            for stmt in [
                "DELETE FROM url_cache WHERE content_hash IN (SELECT value FROM json_each(?))",
                "DELETE FROM cache WHERE content_hash IN (SELECT value FROM json_each(?))",
            ] {
                cache_entries += sqlx::query(stmt)
                    .bind(&hashes)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
            }
        }
        tx.commit().await?;
        Ok(Some(DeletedTask {
            deleted_now: true,
            uploads: items
                .iter()
                .filter_map(|(input, _)| crate::upload_path(input))
                .collect(),
            cache_entries,
        }))
    }

    async fn append_samples(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
        samples: &[Sample],
        fence: Fence<'_>,
    ) -> Result<bool> {
        if samples.is_empty() {
            return Ok(false);
        }
        let mut tx = self.pool.begin().await?;
        for sample in samples {
            let class_json = serde_json::to_string(&sample.classification)?;
            // INSERT … SELECT … WHERE, so a fenced-out write inserts nothing
            // (and a deleted task's frames are not written again).
            let res = sqlx::query(
                "INSERT INTO frames (task_id, item_idx, label, frame_index, timestamp, class_json)
                 SELECT ?, ?, ?, ?, ?, ?
                 WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
                 ON CONFLICT(task_id, item_idx, label, frame_index) DO UPDATE SET
                    timestamp = excluded.timestamp,
                    class_json = excluded.class_json",
            )
            .bind(task_id)
            .bind(item as i64)
            .bind(label)
            .bind(sample.index as i64)
            .bind(sample.start)
            .bind(class_json)
            .bind(fence.token())
            .bind(task_id)
            .bind(fence.token())
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(false); // dropping `tx` rolls it back
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn load_samples(&self, task_id: &str, item: usize, label: &str) -> Result<Vec<Sample>> {
        let rows = sqlx::query(
            "SELECT frame_index, timestamp, class_json
             FROM frames WHERE task_id = ? AND item_idx = ? AND label = ?
             ORDER BY frame_index",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .fetch_all(&self.pool)
        .await?;

        let mut samples = Vec::with_capacity(rows.len());
        for r in rows {
            let index: i64 = r.try_get("frame_index")?;
            let timestamp: f64 = r.try_get("timestamp")?;
            let class_json: String = r.try_get("class_json")?;
            let classification: Classification = serde_json::from_str(&class_json)?;
            samples.push(Sample::frame(index as u32, timestamp, classification));
        }
        Ok(samples)
    }

    async fn set_steps_completed(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
        steps: u32,
        fence: Fence<'_>,
    ) -> Result<bool> {
        // Upsert so a scan that hasn't recorded a result row yet still works;
        // INSERT … SELECT … WHERE, so a fenced-out write inserts nothing.
        let res = sqlx::query(
            "INSERT INTO model_results (task_id, item_idx, label, state, steps_completed)
             SELECT ?, ?, ?, 'processing', ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(task_id, item_idx, label) DO UPDATE SET
                steps_completed = excluded.steps_completed",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .bind(steps as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn steps_completed(&self, task_id: &str, item: usize, label: &str) -> Result<u32> {
        let v: Option<i64> = sqlx::query_scalar(
            "SELECT steps_completed FROM model_results
             WHERE task_id = ? AND item_idx = ? AND label = ?",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .fetch_optional(&self.pool)
        .await?;
        Ok(v.unwrap_or(0) as u32)
    }

    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>> {
        let rows = sqlx::query("SELECT state, COUNT(*) AS n FROM tasks GROUP BY state")
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let state = r.try_get::<String, _>("state")?.parse::<TaskState>()?;
            let n: i64 = r.try_get("n")?;
            out.push((state, n as u64));
        }
        Ok(out)
    }

    async fn load_incomplete_tasks(&self) -> Result<Vec<Task>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE state IN ('queued', 'processing') ORDER BY created_at",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut tasks = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = self.load_task(&id).await? {
                tasks.push(t);
            }
        }
        Ok(tasks)
    }

    async fn increment_attempts(&self, id: &str) -> Result<u32> {
        let n: i64 = sqlx::query_scalar(
            "UPDATE tasks SET attempts = attempts + 1, updated_at = ? WHERE id = ? RETURNING attempts",
        )
        .bind(now())
        .bind(id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n as u32)
    }

    fn shared(&self) -> bool {
        false
    }

    async fn claimable_tasks(
        &self,
        mode: ClaimMode,
        node: &str,
        skip: &[String],
        grace: Duration,
        after: Option<&TaskCursor>,
        limit: usize,
    ) -> Result<Vec<Claimable>> {
        let mut sql = format!(
            "SELECT {CLAIMABLE_FIELDS}
             FROM tasks
             WHERE {CLAIMABLE_STATE} AND {} AND id NOT IN (SELECT value FROM json_each(?))",
            lease_clause(mode)
        );
        let mut binds = vec![
            Bind::Text(Some(node.into())),
            Bind::Text(Some(node.into())),
            Bind::Int(grace.as_millis() as i64),
            Bind::Text(Some(serde_json::to_string(skip)?)),
        ];
        if mode != ClaimMode::Force {
            sql.push_str(" AND ");
            sql.push_str(PIN_CLAUSE);
            binds.push(Bind::Text(Some(node.into())));
            binds.push(Bind::Int(grace.as_millis() as i64));
        }
        if let Some(c) = after {
            sql.push_str(" AND (created_at > ? OR (created_at = ? AND id > ?))");
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Text(Some(c.id.clone())));
        }
        sql.push_str(&format!(" ORDER BY created_at, id LIMIT {}", limit.max(1)));
        // Assembled from fixed fragments and `?` placeholders only.
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in binds {
            q = match b {
                Bind::Text(v) => q.bind(v),
                Bind::Int(v) => q.bind(v),
            };
        }
        let mut out = Vec::new();
        for r in q.fetch_all(&self.pool).await? {
            out.push(Claimable {
                id: r.try_get("id")?,
                state: r.try_get::<String, _>("state")?.parse()?,
                created_at: r.try_get("created_at")?,
                abandoned_pin: r.try_get("abandoned_pin")?,
                pinned_here: r.try_get("pinned_here")?,
                stale: r.try_get("stale")?,
            });
        }
        Ok(out)
    }

    async fn claim_task(
        &self,
        id: &str,
        lease: &Lease<'_>,
        mode: ClaimMode,
        grace: Duration,
    ) -> Result<Option<u32>> {
        // SET's right-hand sides see the row as it was: `claim` is the one
        // being replaced.
        let mut sql = format!(
            "UPDATE tasks SET attempts = attempts + (CASE WHEN claim IS NOT NULL THEN 1 ELSE 0 END),
                claim = ?, claimed_by = ?, lease_until = {} + ?
             WHERE id = ? AND {CLAIMABLE_STATE} AND {}",
            now_ms!(),
            lease_clause(mode)
        );
        if mode != ClaimMode::Force {
            sql.push_str(" AND ");
            sql.push_str(PIN_CLAUSE);
        }
        sql.push_str(" RETURNING attempts");
        let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .bind(lease.token)
            .bind(holder(lease))
            .bind(ttl_ms(lease))
            .bind(id);
        if mode != ClaimMode::Force {
            q = q.bind(lease.node).bind(grace.as_millis() as i64);
        }
        Ok(q.fetch_optional(&self.pool).await?.map(|n| n as u32))
    }

    async fn renew_claims(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewal>> {
        let mut out = Vec::with_capacity(held.len());
        for h in held {
            let state: Option<String> = sqlx::query_scalar(concat!(
                "UPDATE tasks SET lease_until = ",
                now_ms!(),
                " + ? WHERE id = ? AND claim = ? RETURNING state"
            ))
            .bind(ttl.as_millis() as i64)
            .bind(&h.task_id)
            .bind(&h.token)
            .fetch_optional(&self.pool)
            .await?;
            out.push(match state {
                Some(s) => Renewal::Held(s.parse()?),
                None => Renewal::Lost,
            });
        }
        Ok(out)
    }

    async fn release_claims(&self, held: &[Held]) -> Result<u64> {
        let mut released = 0;
        for h in held {
            let res = sqlx::query(concat!(
                "UPDATE tasks SET claim = NULL, claimed_by = NULL, lease_until = ",
                now_ms!(),
                " WHERE id = ? AND claim = ?"
            ))
            .bind(&h.task_id)
            .bind(&h.token)
            .execute(&self.pool)
            .await?;
            released += res.rows_affected();
        }
        Ok(released)
    }

    async fn items_pending_webhook(&self) -> Result<Vec<PendingWebhook>> {
        let rows = sqlx::query(
            "SELECT task_id, idx FROM items
             WHERE webhook_delivered = 0 AND state IN ('completed', 'failed', 'cancelled')",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let task_id: String = r.try_get("task_id")?;
            let idx: i64 = r.try_get("idx")?;
            out.push(PendingWebhook {
                task_id,
                item_index: idx as usize,
            });
        }
        Ok(out)
    }

    async fn claim_pending_webhooks(
        &self,
        holder: &str,
        target: Option<&str>,
        mode: ClaimMode,
        ttl: Duration,
        limit: usize,
    ) -> Result<Vec<PendingWebhook>> {
        let open = delivery_clause(mode);
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET webhook_claim = ?, webhook_claim_until = {} + ?
             WHERE rowid IN (SELECT rowid FROM items
                 WHERE webhook_delivered = 0 AND state IN ('completed', 'failed', 'cancelled')
                   AND (? IS NULL OR webhook_target IS NULL OR webhook_target = ?)
                   AND {open}
                 ORDER BY random() LIMIT ?)
             RETURNING task_id, idx",
            now_ms!()
        )))
        .bind(holder)
        .bind(ttl.as_millis() as i64)
        .bind(target)
        .bind(target)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let task_id: String = r.try_get("task_id")?;
            let idx: i64 = r.try_get("idx")?;
            out.push(PendingWebhook {
                task_id,
                item_index: idx as usize,
            });
        }
        Ok(out)
    }

    async fn renew_webhook_claims(
        &self,
        holder: &str,
        items: &[PendingWebhook],
        ttl: Duration,
    ) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(items.len());
        for p in items {
            let res = sqlx::query(concat!(
                "UPDATE items SET webhook_claim_until = ",
                now_ms!(),
                " + ? WHERE task_id = ? AND idx = ? AND webhook_delivered = 0 AND webhook_claim = ?"
            ))
            .bind(ttl.as_millis() as i64)
            .bind(&p.task_id)
            .bind(p.item_index as i64)
            .bind(holder)
            .execute(&self.pool)
            .await?;
            out.push(res.rows_affected() > 0);
        }
        Ok(out)
    }

    async fn release_webhook_claim(
        &self,
        task_id: &str,
        item: usize,
        holder: &str,
    ) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE items SET webhook_claim = NULL, webhook_claim_until = NULL
             WHERE task_id = ? AND idx = ? AND webhook_delivered = 0 AND webhook_claim = ?",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(holder)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn mark_webhook_delivered(
        &self,
        task_id: &str,
        item: usize,
        holder: &str,
    ) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE items SET webhook_delivered = 1, webhook_claim = NULL, webhook_claim_until = NULL
             WHERE task_id = ? AND idx = ? AND webhook_delivered = 0 AND webhook_claim = ?",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(holder)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn set_item_retries(
        &self,
        task_id: &str,
        item: usize,
        retries: u32,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET retries = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(retries as i64)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    async fn set_item_content_hash(
        &self,
        task_id: &str,
        item: usize,
        content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET content_hash = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(content_hash)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    async fn set_item_stopped_by(
        &self,
        task_id: &str,
        item: usize,
        model: Option<&str>,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET stopped_by = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(model)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    async fn set_item_pipeline_revision(
        &self,
        task_id: &str,
        item: usize,
        revision: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET pipeline_revision = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(revision)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        let res =
            sqlx::query("DELETE FROM tasks WHERE state IN ('completed', 'failed', 'cancelled', 'deleted') AND updated_at < ?")
                .bind(cutoff_unix_secs)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected())
    }

    async fn cache_lookup(
        &self,
        content_hash: &str,
        model: &str,
        revision: &str,
        fresh_after: i64,
    ) -> Result<Option<ModelOutput>> {
        let row = sqlx::query(
            "SELECT output_json FROM cache
             WHERE content_hash = ? AND model = ? AND revision = ? AND created_at >= ?",
        )
        .bind(content_hash)
        .bind(model)
        .bind(revision)
        .bind(fresh_after)
        .fetch_optional(&self.pool)
        .await?;
        match row {
            Some(r) => {
                let json: String = r.get("output_json");
                Ok(Some(serde_json::from_str(&json)?))
            }
            None => Ok(None),
        }
    }

    async fn cache_store(
        &self,
        task_id: &str,
        content_hash: &str,
        model: &str,
        revision: &str,
        output: &ModelOutput,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let json = serde_json::to_string(output)?;
        let res = sqlx::query(
            "INSERT INTO cache (content_hash, model, revision, output_json, created_at)
             SELECT ?, ?, ?, ?, ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(content_hash, model, revision) DO UPDATE SET
                output_json = excluded.output_json, created_at = excluded.created_at",
        )
        .bind(content_hash)
        .bind(model)
        .bind(revision)
        .bind(json)
        .bind(now())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn url_cache_lookup(
        &self,
        url_hash: &str,
        model: &str,
        revision: &str,
        fresh_after: i64,
    ) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT content_hash FROM url_cache
             WHERE url_hash = ? AND model = ? AND revision = ? AND created_at >= ?",
        )
        .bind(url_hash)
        .bind(model)
        .bind(revision)
        .bind(fresh_after)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get::<String, _>("content_hash")))
    }

    async fn url_cache_store(
        &self,
        task_id: &str,
        url_hash: &str,
        model: &str,
        revision: &str,
        content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(
            "INSERT INTO url_cache (url_hash, model, revision, content_hash, created_at)
             SELECT ?, ?, ?, ?, ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(url_hash, model, revision) DO UPDATE SET
                content_hash = excluded.content_hash, created_at = excluded.created_at",
        )
        .bind(url_hash)
        .bind(model)
        .bind(revision)
        .bind(content_hash)
        .bind(now())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let a = sqlx::query("DELETE FROM cache WHERE created_at < ?")
            .bind(cutoff_unix_secs)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let b = sqlx::query("DELETE FROM url_cache WHERE created_at < ?")
            .bind(cutoff_unix_secs)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(a + b)
    }

    async fn auth_key(&self) -> Result<Option<SharedKey>> {
        let row: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT public_key, created_by FROM auth_key WHERE slot = 'current'")
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(public_key, node)| SharedKey { public_key, node }))
    }

    async fn publish_auth_key(&self, public_key: &str, node: &str) -> Result<SharedKey> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO auth_key (slot, public_key, created_by, created_at)
             VALUES ('current', ?, ?, ?) ON CONFLICT(slot) DO NOTHING",
        )
        .bind(public_key)
        .bind(node)
        .bind(now())
        .execute(&mut *tx)
        .await?;
        let (public_key, node): (String, Option<String>) =
            sqlx::query_as("SELECT public_key, created_by FROM auth_key WHERE slot = 'current'")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(SharedKey { public_key, node })
    }

    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO auth_key (slot, public_key, created_by, created_at)
             VALUES ('current', ?, ?, ?)
             ON CONFLICT(slot) DO UPDATE SET public_key = excluded.public_key,
                created_by = excluded.created_by, created_at = excluded.created_at",
        )
        .bind(public_key)
        .bind(node)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn add_revocation(&self, revocation: &Revocation) -> Result<()> {
        sqlx::query(
            "INSERT INTO revocations (kind, value, revoked_at) VALUES (?, ?, ?)
             ON CONFLICT(kind, value) DO UPDATE SET revoked_at = excluded.revoked_at",
        )
        .bind(revocation.kind())
        .bind(revocation.value())
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool> {
        let res = sqlx::query("DELETE FROM revocations WHERE kind = ? AND value = ?")
            .bind(revocation.kind())
            .bind(revocation.value())
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn revocations(&self) -> Result<Vec<Revocation>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT kind, value FROM revocations ORDER BY kind, value")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(kind, value)| Revocation::from_parts(&kind, &value))
            .collect())
    }

    async fn blocklist_create(&self, list: &str) -> Result<ListHeader> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO pdq_list (list, version, epoch, count, purged_version, created_at)
             VALUES (?, 0, lower(hex(randomblob(16))), 0, 0, ?) ON CONFLICT(list) DO NOTHING",
        )
        .bind(list)
        .bind(now())
        .execute(&mut *tx)
        .await?;
        let header = list_header(&mut tx, list).await?;
        tx.commit().await?;
        header.ok_or_else(|| StorageError::NoSuchList(list.to_string()))
    }

    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>> {
        let mut conn = self.pool.acquire().await?;
        list_header(&mut conn, list).await
    }

    async fn blocklist_apply(
        &self,
        list: &str,
        adds: &[BlockedHash],
        removes: &[String],
        actor: &str,
    ) -> Result<ListVersion> {
        let (adds, removes) = crate::blocklist_write(adds, removes)?;
        let ts = now();
        let mut tx = self.pool.begin().await?;
        // The bump first: a transaction that reads before it writes fails
        // with SQLITE_BUSY_SNAPSHOT (no busy wait) when another writer
        // commits in between. A write that changes nothing rolls it back.
        let Some((version, epoch)) = sqlx::query_as::<_, (i64, String)>(
            "UPDATE pdq_list SET version = version + 1 WHERE list = ? RETURNING version, epoch",
        )
        .bind(list)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Err(StorageError::NoSuchList(list.to_string()));
        };
        let (mut changed, mut gained) = (0u64, 0i64);
        for add in &adds {
            let old: Option<(bool, bool)> = sqlx::query_as(
                "SELECT removed = 0, removed = 0 AND category = ? AND reference IS ?
                 FROM pdq_entry WHERE list = ? AND hash = ?",
            )
            .bind(i64::from(add.category))
            .bind(add.reference.as_deref())
            .bind(list)
            .bind(&add.hash)
            .fetch_optional(&mut *tx)
            .await?;
            let active = match old {
                Some((_, true)) => continue,
                Some((active, _)) => active,
                None => false,
            };
            sqlx::query(
                "INSERT INTO pdq_entry
                    (list, hash, category, reference, removed, version, updated_by, updated_at)
                 VALUES (?, ?, ?, ?, 0, ?, ?, ?)
                 ON CONFLICT(list, hash) DO UPDATE SET category = excluded.category,
                    reference = excluded.reference, removed = 0, version = excluded.version,
                    updated_by = excluded.updated_by, updated_at = excluded.updated_at",
            )
            .bind(list)
            .bind(&add.hash)
            .bind(i64::from(add.category))
            .bind(add.reference.as_deref())
            .bind(version)
            .bind(actor)
            .bind(ts)
            .execute(&mut *tx)
            .await?;
            changed += 1;
            if !active {
                gained += 1;
            }
        }
        for hash in &removes {
            let n = sqlx::query(
                "UPDATE pdq_entry SET removed = 1, reference = NULL, version = ?, updated_by = ?,
                    updated_at = ?
                 WHERE list = ? AND hash = ? AND removed = 0",
            )
            .bind(version)
            .bind(actor)
            .bind(ts)
            .bind(list)
            .bind(hash)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            changed += n;
            gained -= n as i64;
        }
        if changed == 0 {
            tx.rollback().await?;
            return Ok(ListVersion {
                version: (version - 1) as u64,
                epoch,
                changed: 0,
            });
        }
        sqlx::query("UPDATE pdq_list SET count = count + ? WHERE list = ?")
            .bind(gained)
            .bind(list)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(ListVersion {
            version: version as u64,
            epoch,
            changed,
        })
    }

    async fn blocklist_remove_reference(
        &self,
        list: &str,
        reference: &str,
        actor: &str,
    ) -> Result<(ListVersion, Vec<String>)> {
        if reference.is_empty() {
            return Err(StorageError::Invalid("the reference is empty".into()));
        }
        let mut tx = self.pool.begin().await?;
        // The bump first, as in `blocklist_apply`.
        let Some((version, epoch)) = sqlx::query_as::<_, (i64, String)>(
            "UPDATE pdq_list SET version = version + 1 WHERE list = ? RETURNING version, epoch",
        )
        .bind(list)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Err(StorageError::NoSuchList(list.to_string()));
        };
        // One range of `idx_pdq_entry_reference`.
        let mut removed: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "UPDATE pdq_entry SET removed = 1, reference = NULL, version = ?, updated_by = ?,
                updated_at = ?
             WHERE list = ? AND reference = ? AND removed = 0 AND {PDQ_ENTRY_VALID}
             RETURNING hash"
        )))
        .bind(version)
        .bind(actor)
        .bind(now())
        .bind(list)
        .bind(reference)
        .fetch_all(&mut *tx)
        .await?;
        if removed.is_empty() {
            tx.rollback().await?;
            return Ok((
                ListVersion {
                    version: (version - 1) as u64,
                    epoch,
                    changed: 0,
                },
                removed,
            ));
        }
        sqlx::query("UPDATE pdq_list SET count = count - ? WHERE list = ?")
            .bind(removed.len() as i64)
            .bind(list)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        removed.sort();
        Ok((
            ListVersion {
                version: version as u64,
                epoch,
                changed: removed.len() as u64,
            },
            removed,
        ))
    }

    async fn blocklist_changes(
        &self,
        list: &str,
        after: (u64, &str),
        limit: usize,
    ) -> Result<Vec<BlocklistChange>> {
        let Some((version, hash, limit)) = crate::blocklist_cursor(after, limit) else {
            return Ok(Vec::new());
        };
        // The row-value comparison is one range of `idx_pdq_entry_version`.
        let rows: Vec<(String, i64, Option<String>, bool, i64)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT hash, category, reference, removed, version FROM pdq_entry
                 WHERE list = ? AND (version, hash) > (?, ?) AND {PDQ_ENTRY_VALID}
                 ORDER BY version, hash LIMIT ?"
            )))
            .bind(list)
            .bind(version)
            .bind(hash)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(
                |(hash, category, reference, removed, version)| BlocklistChange {
                    entry: BlockedHash {
                        hash,
                        category: category as u32,
                        reference,
                    },
                    removed,
                    version: version as u64,
                },
            )
            .collect())
    }

    async fn blocklist_page(
        &self,
        list: &str,
        after_hash: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BlockedHash>> {
        let (after, limit) = crate::blocklist_page_cursor(after_hash, limit);
        let rows: Vec<(String, i64, Option<String>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT hash, category, reference FROM pdq_entry
                 WHERE list = ? AND hash > ? AND removed = 0 AND {PDQ_ENTRY_VALID}
                 ORDER BY hash LIMIT ?"
            )))
            .bind(list)
            .bind(after)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(|(hash, category, reference)| BlockedHash {
                hash,
                category: category as u32,
                reference,
            })
            .collect())
    }

    async fn blocklist_get(&self, list: &str, hash: &str) -> Result<Option<BlockedHash>> {
        let row: Option<(String, i64, Option<String>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT hash, category, reference FROM pdq_entry
                 WHERE list = ? AND hash = ? AND removed = 0 AND {PDQ_ENTRY_VALID}"
            )))
            .bind(list)
            .bind(hash.to_ascii_lowercase())
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(hash, category, reference)| BlockedHash {
            hash,
            category: category as u32,
            reference,
        }))
    }
}

/// The header of `list`, if it exists.
async fn list_header(conn: &mut sqlx::SqliteConnection, list: &str) -> Result<Option<ListHeader>> {
    let row: Option<(i64, String, i64, i64)> =
        sqlx::query_as("SELECT version, epoch, count, purged_version FROM pdq_list WHERE list = ?")
            .bind(list)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(
        row.map(|(version, epoch, count, purged_version)| ListHeader {
            version: version as u64,
            epoch,
            count: count as u64,
            purged_version: purged_version as u64,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use apollo_config::SqliteConfig;
    use apollo_domain::{Classification, Input, Item, Prediction, Sample, Url};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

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
        assert_eq!(store.purge_finished_before(now() + 10).await.unwrap(), 1);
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
        assert_eq!(store.purge_cache_before(now() - 3600).await.unwrap(), 0);
        assert!(
            store
                .cache_lookup("h", "m", "main", 0)
                .await
                .unwrap()
                .is_some()
        );

        assert_eq!(store.purge_cache_before(now() + 10).await.unwrap(), 2);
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
