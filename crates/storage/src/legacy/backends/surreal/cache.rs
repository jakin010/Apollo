use std::time::SystemTime;

use apollo_domain::{ModelOutput, SystemTimeExt};

use super::SurrealStorage;
use super::item::held;
use crate::Fence;
use crate::error::Result;

/// Cache a model output while the fence holds; returns whether it did. Like
/// [`APPEND_SAMPLES`](super::sample::APPEND_SAMPLES), it writes the task row too, so it can't land after a
/// delete of the task, which removed the content's entries.
const CACHE_STORE: &str = concat!(
    "IF ",
    held!(),
    " {
        UPSERT type::record('cache', [$ch, $model, $rev]) SET
            content_hash = $ch, model = $model, revision = $rev,
            output_json = $output, created_at = $ts;
        UPDATE type::record('task', $tid) SET touch = rand::uuid();
        true
    } ELSE { false }"
);

/// Record a URL's content hash while the fence holds (see [`CACHE_STORE`]).
const URL_CACHE_STORE: &str = concat!(
    "IF ",
    held!(),
    " {
        UPSERT type::record('url_cache', [$uh, $model, $rev]) SET
            url_hash = $uh, model = $model, revision = $rev,
            content_hash = $ch, created_at = $ts;
        UPDATE type::record('task', $tid) SET touch = rand::uuid();
        true
    } ELSE { false }"
);

/// Entries removed per purge statement.
const PURGE_BATCH: usize = 1000;

impl SurrealStorage {
    pub(super) async fn surreal_cache_lookup(
        &self, content_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<ModelOutput>> {
        let mut resp = self
            .db
            .query(
                "SELECT VALUE output_json FROM ONLY type::record('cache', [$ch, $model, $rev])
                 WHERE created_at >= $fresh",
            )
            .bind(("ch", content_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("fresh", fresh_after))
            .await?;
        let json: Option<String> = resp.take(0)?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub(super) async fn surreal_cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, revision: &str,
        output: &ModelOutput, fence: Fence<'_>,
    ) -> Result<bool> {
        let json = serde_json::to_string(output)?;
        let mut resp = self
            .db
            .query(CACHE_STORE)
            .bind(("tid", task_id.to_string()))
            .bind(("ch", content_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("output", json))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_url_cache_lookup(
        &self, url_hash: &str, model: &str, revision: &str, fresh_after: i64,
    ) -> Result<Option<String>> {
        let mut resp = self
            .db
            .query(
                "SELECT VALUE content_hash FROM ONLY type::record('url_cache', [$uh, $model, $rev])
                 WHERE created_at >= $fresh",
            )
            .bind(("uh", url_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("fresh", fresh_after))
            .await?;
        Ok(resp.take(0)?)
    }

    pub(super) async fn surreal_url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, revision: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool> {
        let mut resp = self
            .db
            .query(URL_CACHE_STORE)
            .bind(("tid", task_id.to_string()))
            .bind(("uh", url_hash.to_string()))
            .bind(("model", model.to_string()))
            .bind(("rev", revision.to_string()))
            .bind(("ch", content_hash.to_string()))
            .bind(("fence", fence.token().map(str::to_string)))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let written: Option<bool> = resp.take(0)?;
        Ok(written == Some(true))
    }

    pub(super) async fn surreal_purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        let mut purged = 0;
        for table in ["cache", "url_cache"] {
            // In batches: one statement for a large cache would be one huge
            // transaction.
            let sql = format!(
                "DELETE (SELECT VALUE id FROM {table} WHERE created_at < $cutoff LIMIT $limit)
                 RETURN VALUE $before.created_at"
            );
            loop {
                let mut resp = self
                    .db
                    .query(sql.as_str())
                    .bind(("cutoff", cutoff_unix_secs))
                    .bind(("limit", PURGE_BATCH as i64))
                    .await?;
                let removed: Vec<i64> = resp.take(0)?;
                purged += removed.len() as u64;
                if removed.len() < PURGE_BATCH {
                    break;
                }
            }
        }
        Ok(purged)
    }
}
