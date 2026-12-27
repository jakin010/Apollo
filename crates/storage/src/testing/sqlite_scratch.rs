use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::SqliteConnectOptions;
use tempfile::TempDir;

use apollo_config::SqliteConfig;

use super::Dump;
use crate::backends::SqliteStorage;

/// Now on the database's clock, in milliseconds, as the store keeps lease and
/// claim expiries.
macro_rules! now_ms {
    () => {
        "CAST(unixepoch('subsec') * 1000 AS INTEGER)"
    };
}

/// A fresh database for one test on the new store's schema, in a temp file
/// that is removed on drop.
pub struct SqliteScratch {
    store: Arc<SqliteStorage>,
    pool: SqlitePool,
    path: PathBuf,
    // Dropped last, after the pools that hold the file open.
    _dir: TempDir,
}

impl SqliteScratch {
    /// A migrated database.
    pub async fn create() -> Self {
        let scratch = Self::create_empty().await;
        scratch
            .store
            .migrate()
            .await
            .expect("migrating the test database");
        scratch
    }

    /// Like [`SqliteScratch::create`], without the schema: as a new database
    /// is before the first instance starts on it.
    pub async fn create_empty() -> Self {
        let dir = tempfile::tempdir().expect("creating the test database's folder");
        let path = dir.path().join("store.db");
        let config = SqliteConfig {
            path: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let store = SqliteStorage::connect(&config)
            .await
            .expect("opening the test database");
        let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(&path))
            .await
            .expect("opening the test database");
        Self {
            store: Arc::new(store),
            pool,
            path,
            _dir: dir,
        }
    }

    /// The `[database.sqlite]` section for this database.
    pub fn config(&self) -> SqliteConfig {
        SqliteConfig {
            path: self.path.to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The new store, on this database.
    pub fn store(&self) -> Arc<SqliteStorage> {
        self.store.clone()
    }

    /// A pool of its own on this database, for planting and reading rows.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn dump(&self) -> Dump {
        Dump::of_sqlite(&self.pool).await
    }

    /// The bytes of the database file, once all that was written is in it and
    /// the write-ahead log is empty.
    pub async fn file(&self) -> Vec<u8> {
        let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&self.pool)
            .await
            .expect("checkpointing the database");
        assert_eq!(busy, 0, "a connection kept the checkpoint from finishing");
        std::fs::read(&self.path).expect("reading the database file")
    }

    /// The tasks that wait under a claim, or are held without one.
    pub async fn held_against_the_rule(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT id FROM tasks
             WHERE (state = 'queued' AND (claim IS NOT NULL OR claimed_by IS NOT NULL))
                OR (state = 'processing' AND (claim IS NULL OR claimed_by IS NULL))",
        )
        .fetch_all(&self.pool)
        .await
        .expect("reading who holds what")
    }

    /// A task's attempts.
    pub async fn attempts(&self, task_id: &str) -> u32 {
        let attempts: Option<i64> = sqlx::query_scalar("SELECT attempts FROM tasks WHERE id = ?")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await
            .expect("reading a task's attempts");
        u32::try_from(attempts.expect("the task row")).expect("a task's attempts as a u32")
    }

    /// Who holds a task's claim (`<node>/<process>`), if anyone, and whether
    /// its lease is still running on the database clock.
    pub async fn lease(&self, task_id: &str) -> (Option<String>, bool) {
        let lease: Option<(Option<String>, bool)> = sqlx::query_as(concat!(
            "SELECT claimed_by, COALESCE(lease_until > ",
            now_ms!(),
            ", 0) FROM tasks WHERE id = ?"
        ))
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await
        .expect("reading a lease");
        lease.expect("the task row")
    }

    /// End a task's lease `ago` ago on the database clock, as if its holder
    /// had stopped renewing it then (its claim stays).
    pub async fn expire_lease(&self, task_id: &str, ago: Duration) {
        let expired = sqlx::query(concat!(
            "UPDATE tasks SET lease_until = ",
            now_ms!(),
            " - ? WHERE id = ?"
        ))
        .bind(ago.as_millis() as i64)
        .bind(task_id)
        .execute(&self.pool)
        .await
        .expect("expiring a lease");
        assert_eq!(expired.rows_affected(), 1, "the task row");
    }

    /// Set a task's deadline to `ago` ago on the database clock, whether it
    /// had one or not.
    pub async fn pass_deadline(&self, task_id: &str, ago: Duration) {
        let passed = sqlx::query(concat!(
            "UPDATE tasks SET deadline_at = ",
            now_ms!(),
            " - ? WHERE id = ?"
        ))
        .bind(ago.as_millis() as i64)
        .bind(task_id)
        .execute(&self.pool)
        .await
        .expect("passing a deadline");
        assert_eq!(passed.rows_affected(), 1, "the task row");
    }

    /// Set a task's position in the line to `ago` ago on the database clock, as
    /// if it had been accepted then.
    pub async fn set_queued_at(&self, task_id: &str, ago: Duration) {
        let moved = sqlx::query(concat!(
            "UPDATE tasks SET queued_at = ",
            now_ms!(),
            " - ? WHERE id = ?"
        ))
        .bind(ago.as_millis() as i64)
        .bind(task_id)
        .execute(&self.pool)
        .await
        .expect("setting a task's position");
        assert_eq!(moved.rows_affected(), 1, "the task row");
    }

    /// Break the stored results of a task, so that they can't be read.
    pub async fn break_results(&self, task_id: &str) {
        let broken = sqlx::query("UPDATE results SET triggered = '[1,' WHERE task_id = ?")
            .bind(task_id)
            .execute(&self.pool)
            .await
            .expect("breaking a task's results");
        assert!(broken.rows_affected() > 0, "the task's results");
    }

    /// Break the row of a task, so that it can't be read as one of the line.
    pub async fn break_task(&self, task_id: &str) {
        let broken = sqlx::query("UPDATE tasks SET place = 'nowhere' WHERE id = ?")
            .bind(task_id)
            .execute(&self.pool)
            .await
            .expect("breaking a task");
        assert_eq!(broken.rows_affected(), 1, "the task row");
    }

    /// Break a time of the task's row that only a read of the whole task reads.
    pub async fn break_created_at(&self, task_id: &str) {
        let broken = sqlx::query("UPDATE tasks SET created_at = 'x' WHERE id = ?")
            .bind(task_id)
            .execute(&self.pool)
            .await
            .expect("breaking a task's time");
        assert_eq!(broken.rows_affected(), 1, "the task row");
    }

    /// Break the row of the machine `name`, so that it can't be read.
    pub async fn break_node(&self, name: &str) {
        let broken = sqlx::query("UPDATE nodes SET stopped = 'x' WHERE name = ?")
            .bind(name)
            .execute(&self.pool)
            .await
            .expect("breaking a machine");
        assert_eq!(broken.rows_affected(), 1, "the machine's row");
    }

    /// Set the number of the database's form.
    pub async fn set_form(&self, form: i64) {
        let set = sqlx::query("UPDATE database_form SET form = ?")
            .bind(form)
            .execute(&self.pool)
            .await
            .expect("setting the database's form");
        assert_eq!(set.rows_affected(), 1, "the form's row");
    }

    /// Set when the machine `name` was last seen to `ago` ago on the database
    /// clock.
    pub async fn set_last_seen(&self, name: &str, ago: Duration) {
        let seen = sqlx::query(concat!(
            "UPDATE nodes SET last_seen = ",
            now_ms!(),
            " - ? WHERE name = ?"
        ))
        .bind(ago.as_millis() as i64)
        .bind(name)
        .execute(&self.pool)
        .await
        .expect("setting when a machine was last seen");
        assert_eq!(seen.rows_affected(), 1, "the machine's row");
    }

    /// Who holds a task's FINISHED-event delivery claim, if anyone, and
    /// whether it is still running on the database clock.
    pub async fn outbox_claim(&self, task_id: &str) -> (Option<String>, bool) {
        let claim: Option<(Option<String>, bool)> = sqlx::query_as(concat!(
            "SELECT claim, COALESCE(claim_until > ",
            now_ms!(),
            ", 0) FROM outbox WHERE task_id = ?"
        ))
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await
        .expect("reading a delivery claim");
        claim.expect("the task's outbox row")
    }

    /// End a task's delivery claim `ago` ago on the database clock, as if its
    /// holder had stopped renewing it then (the claim stays).
    pub async fn expire_outbox_claim(&self, task_id: &str, ago: Duration) {
        let expired = sqlx::query(concat!(
            "UPDATE outbox SET claim_until = ",
            now_ms!(),
            " - ? WHERE task_id = ?"
        ))
        .bind(ago.as_millis() as i64)
        .bind(task_id)
        .execute(&self.pool)
        .await
        .expect("expiring a delivery claim");
        assert_eq!(expired.rows_affected(), 1, "the task's outbox row");
    }

    /// Set blocklist `list`'s row to `version` and `epoch` by hand, as a
    /// restored database or a list made again would have them.
    pub async fn set_blocklist_header(&self, list: &str, version: u64, epoch: &str) {
        sqlx::query("UPDATE pdq_list SET version = ?, epoch = ? WHERE list = ?")
            .bind(version as i64)
            .bind(epoch)
            .bind(list)
            .execute(&self.pool)
            .await
            .expect("editing a blocklist's row");
    }
}
