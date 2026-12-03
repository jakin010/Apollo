use sqlx::Row;

use apollo_domain::{Classification, Sample};

use super::SqliteStorage;
use crate::Fence;
use crate::error::Result;
use crate::ext::StoredIntExt;

impl SqliteStorage {
    pub(super) async fn sqlite_append_samples(
        &self, task_id: &str, item: usize, label: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool> {
        if samples.is_empty() {
            return Ok(false);
        }
        let mut tx = self.pool.begin().await?;
        for sample in samples {
            let class_json = serde_json::to_string(&sample.classification)?;
            // INSERT … SELECT … WHERE, so a fenced-out write inserts nothing
            // (and a deleted task's frames are not written again).
            let res = sqlx::query(
                "INSERT INTO frames (task_id, item_idx, label, frame_index, timestamp, class_json)
                 SELECT ?, ?, ?, ?, ?, ?
                 WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
                 ON CONFLICT(task_id, item_idx, label, frame_index) DO UPDATE SET
                    timestamp = excluded.timestamp,
                    class_json = excluded.class_json",
            )
            .bind(task_id)
            .bind(item as i64)
            .bind(label)
            .bind(sample.index as i64)
            .bind(sample.start)
            .bind(class_json)
            .bind(fence.token())
            .bind(task_id)
            .bind(fence.token())
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(false); // dropping `tx` rolls it back
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    pub(super) async fn sqlite_load_samples(
        &self, task_id: &str, item: usize, label: &str,
    ) -> Result<Vec<Sample>> {
        let rows = sqlx::query(
            "SELECT frame_index, timestamp, class_json
             FROM frames WHERE task_id = ? AND item_idx = ? AND label = ?
             ORDER BY frame_index",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .fetch_all(&self.pool)
        .await?;

        let mut samples = Vec::with_capacity(rows.len());
        for r in rows {
            let index: i64 = r.try_get("frame_index")?;
            let timestamp: f64 = r.try_get("timestamp")?;
            let class_json: String = r.try_get("class_json")?;
            let classification: Classification = serde_json::from_str(&class_json)?;
            samples.push(Sample::frame(index.stored()?, timestamp, classification));
        }
        Ok(samples)
    }

    pub(super) async fn sqlite_set_steps_completed(
        &self, task_id: &str, item: usize, label: &str, steps: u32, fence: Fence<'_>,
    ) -> Result<bool> {
        // Upsert so a scan that hasn't recorded a result row yet still works;
        // INSERT … SELECT … WHERE, so a fenced-out write inserts nothing.
        let res = sqlx::query(
            "INSERT INTO model_results (task_id, item_idx, label, state, steps_completed)
             SELECT ?, ?, ?, 'processing', ?
             WHERE ? IS NULL OR EXISTS (SELECT 1 FROM tasks WHERE id = ? AND claim = ?)
             ON CONFLICT(task_id, item_idx, label) DO UPDATE SET
                steps_completed = excluded.steps_completed",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .bind(steps as i64)
        .bind(fence.token())
        .bind(task_id)
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub(super) async fn sqlite_steps_completed(
        &self, task_id: &str, item: usize, label: &str,
    ) -> Result<u32> {
        let v: Option<i64> = sqlx::query_scalar(
            "SELECT steps_completed FROM model_results
             WHERE task_id = ? AND item_idx = ? AND label = ?",
        )
        .bind(task_id)
        .bind(item as i64)
        .bind(label)
        .fetch_optional(&self.pool)
        .await?;
        Ok(v.unwrap_or(0) as u32)
    }
}
