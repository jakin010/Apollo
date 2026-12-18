use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

use apollo_config::SqliteConfig;

use super::schema::{LEGACY_TABLES, SCHEMA};
use crate::error::{Result, StorageError};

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

    /// Create the schema where it is missing, in one transaction. Idempotent.
    /// Fails with [`StorageError::Corrupt`], creating nothing, on a database
    /// the item-era store wrote: there is no migration from it.
    pub async fn migrate(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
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
        for statement in SCHEMA {
            sqlx::query(*statement).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
