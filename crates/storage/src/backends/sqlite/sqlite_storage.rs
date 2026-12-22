use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

use apollo_config::SqliteConfig;

use super::schema::{ADDED_COLUMNS, CLEAR_OLD_TOMBSTONES, INDEXES, LEGACY_TABLES, TABLES};
use crate::error::{Result, StorageError};
use crate::ext::SqlxErrorExt;

/// How long an open that found the new file locked waits before it tries
/// again.
const BUSY_RETRY: Duration = Duration::from_millis(10);

/// SQLite-backed [`Storage`](crate::store::Storage).
pub struct SqliteStorage {
    pub(super) pool: SqlitePool,
}

impl SqliteStorage {
    /// Open (creating if missing) and configure the pool from `[database.sqlite]`.
    pub async fn connect(cfg: &SqliteConfig) -> Result<Self> {
        // With WAL, `synchronous = NORMAL` is the recommended setting: commits
        // skip the per-transaction fsync, the database stays consistent after a
        // crash or power loss, and at worst the last few transactions (scan
        // checkpoints, which resume simply redoes) are lost. Without WAL keep
        // FULL.
        let (journal, synchronous) = if cfg.wal {
            (SqliteJournalMode::Wal, SqliteSynchronous::Normal)
        } else {
            (SqliteJournalMode::Delete, SqliteSynchronous::Full)
        };
        let busy_timeout = Duration::from_millis(cfg.busy_timeout as u64);
        let opts = SqliteConnectOptions::new()
            .filename(&cfg.path)
            .create_if_missing(true)
            .journal_mode(journal)
            .synchronous(synchronous)
            .busy_timeout(busy_timeout)
            .foreign_keys(true)
            // Deleted content is overwritten, not left in the file's free pages.
            .pragma("secure_delete", "ON");
        // Turning a new file to WAL takes an exclusive lock that SQLite's busy
        // timeout doesn't wait for: an open racing another open of the same
        // new file fails at once with "database is locked". It tries again
        // until `busy_timeout` has passed.
        let started = std::time::Instant::now();
        loop {
            match SqlitePoolOptions::new()
                .max_connections(cfg.max_connections.max(1))
                .connect_with(opts.clone())
                .await
            {
                Ok(pool) => return Ok(Self { pool }),
                Err(error) if error.is_busy() && started.elapsed() < busy_timeout => {
                    tokio::time::sleep(BUSY_RETRY).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Create the schema where it is missing and bring an older database up to
    /// it, in one transaction. Idempotent. Fails with
    /// [`StorageError::Corrupt`], creating nothing, on a database the item-era
    /// store wrote: there is no migration from it.
    pub async fn migrate(&self) -> Result<()> {
        // `BEGIN IMMEDIATE`: a deferred transaction that reads first and then
        // writes fails at once with "database is locked" when another process
        // migrates the same new file; the write lock from the start waits out
        // `busy_timeout` instead.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for table in LEGACY_TABLES {
            let legacy: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
            )
            .bind(table)
            .fetch_one(&mut *tx)
            .await?;
            if legacy {
                return Err(StorageError::Corrupt(format!(
                    "the database holds the item-era table `{table}`; the store needs a new database"
                )));
            }
        }
        for table in TABLES {
            sqlx::query(*table).execute(&mut *tx).await?;
        }
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('tasks')")
                .fetch_all(&mut *tx)
                .await?;
        for (column, add) in ADDED_COLUMNS {
            if !columns.iter().any(|c| c == column) {
                sqlx::query(*add).execute(&mut *tx).await?;
            }
        }
        for index in INDEXES {
            sqlx::query(*index).execute(&mut *tx).await?;
        }
        sqlx::query(CLEAR_OLD_TOMBSTONES).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
