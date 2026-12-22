use std::collections::BTreeMap;
use std::time::SystemTime;

use async_trait::async_trait;

use apollo_domain::SystemTimeExt;
use apollo_domain::value::Value;

use super::SqliteStorage;
use crate::Fence;
use crate::error::Result;
use crate::store::CacheStore;

#[async_trait]
impl CacheStore for SqliteStorage {
    async fn cache_lookup(
        &self, content_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<Value>> {
        let json: Option<String> = sqlx::query_scalar(
            "SELECT output_json FROM cache
             WHERE content_hash = ? AND model = ? AND sr1 = ? AND created_at >= ?",
        )
        .bind(content_hash)
        .bind(model)
        .bind(sr1)
        .bind(fresh_after)
        .fetch_optional(&self.pool)
        .await?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    async fn cache_lookup_many(
        &self, content_hashes: &[String], model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<BTreeMap<String, Value>> {
        if content_hashes.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT content_hash, output_json FROM cache
             WHERE content_hash IN (SELECT value FROM json_each(?))
                AND model = ? AND sr1 = ? AND created_at >= ?",
        )
        .bind(serde_json::to_string(content_hashes)?)
        .bind(model)
        .bind(sr1)
        .bind(fresh_after)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(hash, json)| Ok((hash, serde_json::from_str(&json)?)))
            .collect()
    }

    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, sr1: &str, output: &Value,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let json = serde_json::to_string(output)?;
        // One statement, so the claim check and the write are one step.
        let res = sqlx::query(
            "INSERT INTO cache (content_hash, model, sr1, output_json, created_at)
             SELECT ?, ?, ?, ?, ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(content_hash, model, sr1) DO UPDATE SET
                output_json = excluded.output_json, created_at = excluded.created_at",
        )
        .bind(content_hash)
        .bind(model)
        .bind(sr1)
        .bind(json)
        .bind(SystemTime::now().unix_secs())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT content_hash FROM url_cache
             WHERE url_hash = ? AND model = ? AND sr1 = ? AND created_at >= ?",
        )
        .bind(url_hash)
        .bind(model)
        .bind(sr1)
        .bind(fresh_after)
        .fetch_optional(&self.pool)
        .await?)
    }

    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, sr1: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(
            "INSERT INTO url_cache (url_hash, model, sr1, content_hash, created_at)
             SELECT ?, ?, ?, ?, ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(url_hash, model, sr1) DO UPDATE SET
                content_hash = excluded.content_hash, created_at = excluded.created_at",
        )
        .bind(url_hash)
        .bind(model)
        .bind(sr1)
        .bind(content_hash)
        .bind(SystemTime::now().unix_secs())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn purge_cache_before(&self, cutoff: i64) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let cache = sqlx::query("DELETE FROM cache WHERE created_at < ?")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let url_cache = sqlx::query("DELETE FROM url_cache WHERE created_at < ?")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(cache + url_cache)
    }
}
