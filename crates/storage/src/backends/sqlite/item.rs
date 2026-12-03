use std::time::SystemTime;

use apollo_domain::{ItemState, ModelResult, ModelState, SystemTimeExt, TaskError};

use super::SqliteStorage;
use super::webhook::DELIVERY_SET;
use crate::error::Result;
use crate::ext::{SqliteQueryExt, TaskErrorExt};
use crate::{Delivery, Fence};

/// A runner's fence on an item row: no fence, or its task's claim is the
/// token. Binds: the token, the task id, the token.
const ITEM_FENCE: &str =
    "(? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE tasks.id = ? AND tasks.claim = ?))";

/// A result's `triggered_labels` column: a JSON array, `NULL` when empty.
pub(super) fn triggered_to_json(labels: &[u32]) -> Result<Option<String>> {
    if labels.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string(labels)?))
}

/// The `triggered_labels` column read back (`NULL`, as for rows from before
/// it existed: none).
pub(super) fn triggered_from_json(raw: Option<String>) -> Result<Vec<u32>> {
    match raw {
        Some(j) => Ok(serde_json::from_str(&j)?),
        None => Ok(Vec::new()),
    }
}

impl SqliteStorage {
    pub(super) async fn sqlite_set_item_state(
        &self, task_id: &str, item: usize, state: ItemState, error: Option<&TaskError>,
        fence: Fence<'_>, delivery: Delivery<'_>,
    ) -> Result<bool> {
        let finish = state.is_terminal();
        let set = if finish {
            format!(", {DELIVERY_SET}")
        } else {
            String::new()
        };
        let q = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET state = ?, error = ?{set}
             WHERE task_id = ? AND idx = ? AND state IN ('queued', 'processing', 'retrying')
               AND {ITEM_FENCE}"
        )))
        .bind(state.as_str())
        .bind(error.map(TaskError::to_json).transpose()?);
        let q = if finish { q.bind_delivery(delivery) } else { q };
        let res = q
            .bind(task_id)
            .bind(item as i64)
            .bind(fence.token())
            .bind(task_id)
            .bind(fence.token())
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    pub(super) async fn sqlite_set_item_failed(
        &self, task_id: &str, item: usize, error: &TaskError, models: &[String], fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool> {
        let error_json = error.to_json()?;
        let mut tx = self.pool.begin().await?;
        let q = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET state = ?, error = ?, {DELIVERY_SET}
             WHERE task_id = ? AND idx = ? AND state IN ('queued', 'processing', 'retrying')
               AND {ITEM_FENCE}"
        )))
        .bind(ItemState::Failed.as_str())
        .bind(&error_json);
        let res = q
            .bind_delivery(delivery)
            .bind(task_id)
            .bind(item as i64)
            .bind(fence.token())
            .bind(task_id)
            .bind(fence.token())
            .execute(&mut *tx)
            .await?;
        if res.rows_affected() == 0 {
            return Ok(false); // dropping `tx` rolls it back
        }
        for label in models {
            sqlx::query(
                "INSERT INTO model_results (task_id, item_idx, label, state, output_json, error)
                 VALUES (?, ?, ?, ?, NULL, ?)
                 ON CONFLICT(task_id, item_idx, label) DO UPDATE SET
                    state = excluded.state,
                    output_json = excluded.output_json,
                    error = excluded.error,
                    triggered_labels = NULL,
                    low_quality = 0,
                    config_revision = NULL",
            )
            .bind(task_id)
            .bind(item as i64)
            .bind(label)
            .bind(ModelState::Failed.as_str())
            .bind(&error_json)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE tasks SET updated_at = ? WHERE id = ?")
            .bind(SystemTime::now().unix_secs())
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub(super) async fn sqlite_upsert_model_result(
        &self, task_id: &str, item: usize, label: &str, result: &ModelResult, fence: Fence<'_>,
    ) -> Result<bool> {
        let output_json = match &result.output {
            Some(o) => Some(serde_json::to_string(o)?),
            None => None,
        };
        // INSERT … SELECT … WHERE, so a fenced-out write inserts nothing.
        let res = sqlx::query(
            "INSERT INTO model_results
                (task_id, item_idx, label, state, output_json, error, triggered_labels, low_quality,
                 config_revision)
             SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(task_id, item_idx, label) DO UPDATE SET
                state = excluded.state,
                output_json = excluded.output_json,
                error = excluded.error,
                triggered_labels = excluded.triggered_labels,
                low_quality = excluded.low_quality,
                config_revision = excluded.config_revision",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .bind(result.state.as_str())
        .bind(output_json)
        .bind(result.error.as_ref().map(TaskError::to_json).transpose()?)
        .bind(triggered_to_json(&result.triggered_labels)?)
        .bind(result.low_quality)
        .bind(result.config_revision.as_deref())
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    pub(super) async fn sqlite_set_item_retries(
        &self, task_id: &str, item: usize, retries: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET retries = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(retries as i64)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    pub(super) async fn sqlite_set_item_content_hash(
        &self, task_id: &str, item: usize, content_hash: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET content_hash = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(content_hash)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    pub(super) async fn sqlite_set_item_stopped_by(
        &self, task_id: &str, item: usize, model: Option<&str>, fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET stopped_by = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(model)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }

    pub(super) async fn sqlite_set_item_pipeline_revision(
        &self, task_id: &str, item: usize, revision: &str, fence: Fence<'_>,
    ) -> Result<bool> {
        let res = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE items SET pipeline_revision = ? WHERE task_id = ? AND idx = ? AND {ITEM_FENCE}"
        )))
        .bind(revision)
        .bind(task_id)
        .bind(item as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Ok(false);
        }
        self.touch(task_id).await?;
        Ok(true)
    }
}
