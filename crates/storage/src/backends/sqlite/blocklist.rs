use std::time::SystemTime;

use apollo_domain::{BlockedHash, BlocklistChange, BlocklistWrite, ListHeader, SystemTimeExt};

use super::SqliteStorage;
use crate::error::{Result, StorageError};
use crate::ext::StoredIntExt;
use crate::{ChangeCursor, ListVersion, PageCursor};

/// A blocklist entry row of the stored shape (rows written by hand may not
/// be): a lowercase PDQ hash, a `u32` category, an integer version.
const PDQ_ENTRY_VALID: &str = "typeof(hash) = 'text' AND length(hash) = 64
    AND hash NOT GLOB '*[^0-9a-f]*'
    AND typeof(category) = 'integer' AND category BETWEEN 0 AND 4294967295
    AND typeof(version) = 'integer' AND removed IN (0, 1)
    AND (reference IS NULL OR typeof(reference) = 'text')";

impl SqliteStorage {
    pub(super) async fn sqlite_blocklist_create(&self, list: &str) -> Result<ListHeader> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO pdq_list (list, version, epoch, count, purged_version, created_at)
             VALUES (?, 0, lower(hex(randomblob(16))), 0, 0, ?) ON CONFLICT(list) DO NOTHING",
        )
        .bind(list)
        .bind(SystemTime::now().unix_secs())
        .execute(&mut *tx)
        .await?;
        let header = Self::list_header(&mut tx, list).await?;
        tx.commit().await?;
        header.ok_or_else(|| StorageError::NoSuchList(list.to_string()))
    }

    pub(super) async fn sqlite_blocklist_header(&self, list: &str) -> Result<Option<ListHeader>> {
        let mut conn = self.pool.acquire().await?;
        Self::list_header(&mut conn, list).await
    }

    pub(super) async fn sqlite_blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion> {
        let BlocklistWrite { adds, removes } = BlocklistWrite::new(adds, removes)?;
        let ts = SystemTime::now().unix_secs();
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
                version: (version - 1).stored()?,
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
            version: version.stored()?,
            epoch,
            changed,
        })
    }

    pub(super) async fn sqlite_blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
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
        .bind(SystemTime::now().unix_secs())
        .bind(list)
        .bind(reference)
        .fetch_all(&mut *tx)
        .await?;
        if removed.is_empty() {
            tx.rollback().await?;
            return Ok((
                ListVersion {
                    version: (version - 1).stored()?,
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
                version: version.stored()?,
                epoch,
                changed: removed.len() as u64,
            },
            removed,
        ))
    }

    pub(super) async fn sqlite_blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>> {
        let Some(cursor) = ChangeCursor::new(after, limit) else {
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
            .bind(cursor.version)
            .bind(cursor.hash)
            .bind(cursor.limit)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|(hash, category, reference, removed, version)| {
                Ok(BlocklistChange {
                    entry: BlockedHash {
                        hash,
                        category: category.stored()?,
                        reference,
                    },
                    removed,
                    version: version.stored()?,
                })
            })
            .collect()
    }

    pub(super) async fn sqlite_blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>> {
        let cursor = PageCursor::new(after_hash, limit);
        let rows: Vec<(String, i64, Option<String>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT hash, category, reference FROM pdq_entry
                 WHERE list = ? AND hash > ? AND removed = 0 AND {PDQ_ENTRY_VALID}
                 ORDER BY hash LIMIT ?"
            )))
            .bind(list)
            .bind(cursor.after)
            .bind(cursor.limit)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|(hash, category, reference)| {
                Ok(BlockedHash {
                    hash,
                    category: category.stored()?,
                    reference,
                })
            })
            .collect()
    }

    pub(super) async fn sqlite_blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<BlockedHash>> {
        let row: Option<(String, i64, Option<String>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT hash, category, reference FROM pdq_entry
                 WHERE list = ? AND hash = ? AND removed = 0 AND {PDQ_ENTRY_VALID}"
            )))
            .bind(list)
            .bind(hash.to_ascii_lowercase())
            .fetch_optional(&self.pool)
            .await?;
        row.map(|(hash, category, reference)| {
            Ok(BlockedHash {
                hash,
                category: category.stored()?,
                reference,
            })
        })
        .transpose()
    }

    /// The header of `list`, if it exists.
    async fn list_header(
        conn: &mut sqlx::SqliteConnection, list: &str,
    ) -> Result<Option<ListHeader>> {
        let row: Option<(i64, String, i64, i64)> = sqlx::query_as(
            "SELECT version, epoch, count, purged_version FROM pdq_list WHERE list = ?",
        )
        .bind(list)
        .fetch_optional(&mut *conn)
        .await?;
        row.map(|(version, epoch, count, purged_version)| {
            Ok(ListHeader {
                version: version.stored()?,
                epoch,
                count: count.stored()?,
                purged_version: purged_version.stored()?,
            })
        })
        .transpose()
    }
}
