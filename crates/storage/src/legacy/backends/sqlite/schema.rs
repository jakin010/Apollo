use super::SqliteStorage;
use crate::error::Result;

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

impl SqliteStorage {
    pub(super) async fn sqlite_migrate(&self) -> Result<()> {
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
            Self::add_column_if_missing(&mut tx, "tasks", column, decl).await?;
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
            Self::add_column_if_missing(&mut tx, "items", column, decl).await?;
        }
        // What fired, worked out when the model ran: a JSON array of label
        // ids (`NULL` when none did), and whether a pdq model had no usable
        // hash of the input; and the model's config revision in that run.
        for (column, decl) in [
            ("triggered_labels", "TEXT"),
            ("low_quality", "INTEGER NOT NULL DEFAULT 0"),
            ("config_revision", "TEXT"),
        ] {
            Self::add_column_if_missing(&mut tx, "model_results", column, decl).await?;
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

    /// Add `column` (with SQL type `decl`) to `table` when an older database lacks
    /// it: `CREATE TABLE IF NOT EXISTS` does not extend an existing table.
    async fn add_column_if_missing(
        tx: &mut sqlx::SqliteConnection, table: &'static str, column: &'static str,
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
}
