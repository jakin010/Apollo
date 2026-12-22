use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use async_trait::async_trait;

use apollo_domain::SystemTimeExt;
use apollo_domain::value::Value;

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::{CacheRow, UrlCacheRow};
use crate::Fence;
use crate::error::Result;
use crate::store::CacheStore;

/// The claim check of a fenced write. Binds: `$fence`, `$task_id`.
macro_rules! held {
    () => {
        "$fence = NONE OR (SELECT VALUE claim FROM ONLY type::record('tasks', $task_id)) = $fence"
    };
}

/// Upserts `$row` under `$key` while the fence holds; returns whether it did.
/// One statement, so the check and the write are one transaction. It writes
/// the task record too, so a delete of the task at the same moment conflicts
/// with it instead of leaving an entry behind.
macro_rules! fenced_upsert {
    ($table:literal) => {
        concat!(
            "IF ",
            held!(),
            " {
                UPSERT type::record('",
            $table,
            "', $key) CONTENT $row RETURN NONE;
                UPDATE type::record('tasks', $task_id) SET touch = rand::uuid() RETURN NONE;
                true
            } ELSE { false }"
        )
    };
}

/// Entries removed per purge statement.
const PURGE_BATCH: usize = 1000;

#[async_trait]
impl CacheStore for SurrealStorage {
    async fn cache_lookup(
        &self, content_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<Value>> {
        let row: Option<CacheRow> = self
            .db
            .query(
                "SELECT content_hash, model, sr1, output_json, created_at
                 FROM ONLY type::record('cache', $key) WHERE created_at >= $fresh",
            )
            .bind(("key", key(content_hash, model, sr1)))
            .bind(("fresh", fresh_after))
            .await?
            .take(0)?;
        Ok(row
            .map(|row| serde_json::from_str(&row.output_json))
            .transpose()?)
    }

    async fn cache_lookup_many(
        &self, content_hashes: &[String], model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<BTreeMap<String, Value>> {
        if content_hashes.is_empty() {
            return Ok(BTreeMap::new());
        }
        let keys: Vec<Vec<String>> = content_hashes
            .iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|hash| key(hash, model, sr1))
            .collect();
        let rows: Vec<CacheRow> = self
            .db
            .query(
                "SELECT content_hash, model, sr1, output_json, created_at
                 FROM $keys.map(|$key| type::record('cache', $key)) WHERE created_at >= $fresh",
            )
            .bind(("keys", keys))
            .bind(("fresh", fresh_after))
            .await?
            .take(0)?;
        rows.into_iter()
            .map(|row| Ok((row.content_hash, serde_json::from_str(&row.output_json)?)))
            .collect()
    }

    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, sr1: &str, output: &Value,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let output_json = serde_json::to_string(output)?;
        let written = retry_conflicts(|| async {
            let row = CacheRow {
                content_hash: content_hash.to_string(),
                model: model.to_string(),
                sr1: sr1.to_string(),
                output_json: output_json.clone(),
                created_at: SystemTime::now().unix_secs(),
            };
            self.db
                .query(fenced_upsert!("cache"))
                .bind(("key", key(content_hash, model, sr1)))
                .bind(("row", row))
                .bind(("task_id", task_id.to_string()))
                .bind(("fence", fence.token().map(str::to_string)))
                .await?
                .take::<Option<bool>>(0)
        })
        .await?;
        Ok(written == Some(true))
    }

    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<String>> {
        let row: Option<UrlCacheRow> = self
            .db
            .query(
                "SELECT url_hash, model, sr1, content_hash, created_at
                 FROM ONLY type::record('url_cache', $key) WHERE created_at >= $fresh",
            )
            .bind(("key", key(url_hash, model, sr1)))
            .bind(("fresh", fresh_after))
            .await?
            .take(0)?;
        Ok(row.map(|row| row.content_hash))
    }

    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, sr1: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let written = retry_conflicts(|| async {
            let row = UrlCacheRow {
                url_hash: url_hash.to_string(),
                model: model.to_string(),
                sr1: sr1.to_string(),
                content_hash: content_hash.to_string(),
                created_at: SystemTime::now().unix_secs(),
            };
            self.db
                .query(fenced_upsert!("url_cache"))
                .bind(("key", key(url_hash, model, sr1)))
                .bind(("row", row))
                .bind(("task_id", task_id.to_string()))
                .bind(("fence", fence.token().map(str::to_string)))
                .await?
                .take::<Option<bool>>(0)
        })
        .await?;
        Ok(written == Some(true))
    }

    async fn purge_cache_before(&self, cutoff: i64) -> Result<u64> {
        let mut purged = 0;
        for table in ["cache", "url_cache"] {
            // In batches: one statement for a large cache would be one huge
            // transaction.
            let sql = format!(
                "DELETE (SELECT VALUE id FROM {table} WHERE created_at < $cutoff LIMIT $limit)
                 RETURN VALUE $before.created_at"
            );
            loop {
                let removed = retry_conflicts(|| async {
                    self.db
                        .query(sql.as_str())
                        .bind(("cutoff", cutoff))
                        .bind(("limit", PURGE_BATCH as i64))
                        .await?
                        .take::<Vec<i64>>(0)
                })
                .await?
                .len();
                purged += removed as u64;
                if removed < PURGE_BATCH {
                    break;
                }
            }
        }
        Ok(purged)
    }
}

/// The record key of a `cache` or `url_cache` entry.
fn key(hash: &str, model: &str, sr1: &str) -> Vec<String> {
    vec![hash.to_string(), model.to_string(), sr1.to_string()]
}
