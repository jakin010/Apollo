use std::time::{Duration, SystemTime};

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{SqliteConnection, SqlitePool};

use apollo_config::SqliteConfig;
use apollo_domain::{Input, SystemTimeExt};

use super::schema::{
    ADDED_COLUMNS, CLEAR_OLD_TOMBSTONES, CONVERT_UNFINISHED, DROP_STATE_INDEX, INDEXES,
    LEGACY_TABLES, RUNNING_MAIN, TABLES, UNTIED_INPUTS,
};
use crate::backends::UnreadTasks;
use crate::backends::database_form::DatabaseForm;
use crate::dto::Node;
use crate::error::{Result, StorageError};
use crate::ext::{InputExt, SqlxErrorExt};

/// How long an open that found the new file locked waits before it tries
/// again.
const BUSY_RETRY: Duration = Duration::from_millis(10);

/// SQLite-backed [`Storage`](crate::store::Storage).
pub struct SqliteStorage {
    pub(super) pool: SqlitePool,
    pub(super) unread: UnreadTasks,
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
                Ok(pool) => {
                    return Ok(Self {
                        pool,
                        unread: UnreadTasks::default(),
                    });
                }
                Err(error) if error.is_busy() && started.elapsed() < busy_timeout => {
                    tokio::time::sleep(BUSY_RETRY).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Create the schema where it is missing and bring an older database up to
    /// it, in one transaction. Idempotent. Also takes in the tasks that an
    /// older Apollo stored since. Creates and changes nothing on a
    /// database it refuses: with [`StorageError::Corrupt`] one the item-era
    /// store wrote, as there is no migration from it, with
    /// [`StorageError::DatabaseTooNew`] one of a newer Apollo, and with
    /// [`StorageError::DatabaseInUse`] an older one that a main runs on.
    pub async fn migrate(&self) -> Result<()> {
        self.migrate_as(None).await
    }

    /// [`migrate`](Self::migrate) for the main `name`: its own row doesn't
    /// refuse the update, and the unfinished tasks with a local file that are
    /// tied to no server are tied to it.
    pub async fn migrate_as(&self, name: Option<&str>) -> Result<()> {
        // `BEGIN IMMEDIATE`: a deferred transaction that reads first and then
        // writes fails at once with "database is locked" when another process
        // migrates the same new file; the write lock from the start waits out
        // `busy_timeout` instead.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for table in LEGACY_TABLES {
            if has_table(&mut tx, table).await? {
                return Err(StorageError::Corrupt(format!(
                    "the database holds the item-era table `{table}`; the store needs a new database"
                )));
            }
        }
        let raise = read_form(&mut tx).await? < DatabaseForm::KNOWN;
        if raise && let Some(main) = running_main(&mut tx, name).await? {
            return Err(DatabaseForm::in_use(main));
        }
        for table in TABLES {
            sqlx::query(*table).execute(&mut *tx).await?;
        }
        for (table, column, add) in ADDED_COLUMNS {
            let present: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
            )
            .bind(table)
            .bind(column)
            .fetch_one(&mut *tx)
            .await?;
            if !present {
                sqlx::query(*add).execute(&mut *tx).await?;
            }
        }
        tie_local_files(&mut tx, name).await?;
        sqlx::query(CONVERT_UNFINISHED).execute(&mut *tx).await?;
        for index in INDEXES {
            sqlx::query(*index).execute(&mut *tx).await?;
        }
        sqlx::query(DROP_STATE_INDEX).execute(&mut *tx).await?;
        sqlx::query(CLEAR_OLD_TOMBSTONES).execute(&mut *tx).await?;
        if raise {
            sqlx::query(
                "INSERT OR REPLACE INTO database_form (slot, form, set_at) VALUES ('current', ?, ?)",
            )
            .bind(DatabaseForm::KNOWN.number())
            .bind(SystemTime::now().unix_secs())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

async fn has_table(conn: &mut SqliteConnection, table: &str) -> Result<bool> {
    let found = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
    )
    .bind(table)
    .fetch_one(conn)
    .await?;
    Ok(found)
}

/// The database's form; one above the known one is refused.
pub(super) async fn read_form(conn: &mut SqliteConnection) -> Result<DatabaseForm> {
    let stored = if has_table(conn, "database_form").await? {
        sqlx::query_scalar("SELECT form FROM database_form WHERE slot = 'current'")
            .fetch_optional(conn)
            .await?
    } else {
        None
    };
    DatabaseForm::from_stored(stored)
}

/// A main other than `name` that runs on the database. One of form 1 may have
/// no `nodes`.
async fn running_main(conn: &mut SqliteConnection, name: Option<&str>) -> Result<Option<String>> {
    if !has_table(conn, "nodes").await? {
        return Ok(None);
    }
    let main = sqlx::query_scalar(RUNNING_MAIN)
        .bind(name)
        .bind(Node::GONE_AFTER.as_millis() as i64)
        .fetch_optional(conn)
        .await?;
    Ok(main)
}

/// Ties the unfinished tasks that read a local file, and are tied to no server,
/// to the main `name`: on SQLite there is no other. Without a name they stay as
/// they are until a main opens the file, and the log has the number of those
/// that are about to be converted.
async fn tie_local_files(conn: &mut SqliteConnection, name: Option<&str>) -> Result<()> {
    let mut local: Vec<(String, String, bool)> =
        sqlx::query_as(UNTIED_INPUTS).fetch_all(&mut *conn).await?;
    local.retain(|(_, spec, _)| Input::stored_reads_local_disk(spec));
    let Some(name) = name else {
        DatabaseForm::warn_untied(local.iter().filter(|(.., converts)| *converts).count());
        return Ok(());
    };
    for (id, ..) in local {
        sqlx::query("UPDATE tasks SET pin = ? WHERE id = ?")
            .bind(name)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}
