use std::time::SystemTime;

use sqlx::Row;

use apollo_domain::{ModelOutput, SystemTimeExt};

use super::SqliteStorage;
use crate::Fence;
use crate::error::Result;

impl SqliteStorage {
    pub(super) async fn sqlite_cache_lookup(
        &self, content_hash: &str, model: &str, revision: &str, fresh_after: i64,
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
                let json: String = r.try_get("output_json")?;
                Ok(Some(serde_json::from_str(&json)?))
            }
            None => Ok(None),
        }
    }

    pub(super) async fn sqlite_cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, revision: &str,
        output: &ModelOutput, fence: Fence<'_>,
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
        .bind(SystemTime::now().unix_secs())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub(super) async fn sqlite_url_cache_lookup(
        &self, url_hash: &str, model: &str, revision: &str, fresh_after: i64,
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
        Ok(row.map(|r| r.try_get("content_hash")).transpose()?)
    }

    pub(super) async fn sqlite_url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, revision: &str, content_hash: &str,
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
        .bind(SystemTime::now().unix_secs())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub(super) async fn sqlite_purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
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
}
