use std::time::SystemTime;

use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use apollo_domain::SystemTimeExt;
use apollo_domain::slot::Slot;

use super::SqliteStorage;
use crate::Fence;
use crate::dto::{StoredUpdate, Update};
use crate::error::Result;
use crate::ext::SlotExt;
use crate::store::ResultStore;

#[async_trait]
impl ResultStore for SqliteStorage {
    async fn write_batch(
        &self, task_id: &str, fence: Fence<'_>, updates: &[(Slot, Update)],
    ) -> Result<bool> {
        if updates.is_empty() {
            return Ok(false);
        }
        let rows = updates
            .iter()
            .map(|(slot, update)| Ok((slot.columns(), update.stored()?)))
            .collect::<Result<Vec<_>>>()?;
        let mut tx = self.pool.begin().await?;
        // The fence check and the one bump, first: it takes the write lock, so
        // nothing changes the claim before the commit.
        let bumped = sqlx::query(
            "UPDATE tasks SET changes = changes + 1, updated_at = ?
             WHERE id = ? AND (? IS NULL OR claim = ?)",
        )
        .bind(SystemTime::now().unix_secs())
        .bind(task_id)
        .bind(fence.token())
        .bind(fence.token())
        .execute(&mut *tx)
        .await?;
        if bumped.rows_affected() == 0 {
            return Ok(false); // dropping `tx` rolls it back
        }
        for ((unit, step), row) in rows {
            // A finished slot keeps its result.
            sqlx::query(
                "INSERT INTO results
                    (task_id, unit, step, model, from_model, state, skip_reason, error,
                     output_json, triggered, content_hash, low_quality, mr1, complete, basis,
                     retries)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(task_id, unit, step) DO UPDATE SET
                    model = excluded.model, from_model = excluded.from_model,
                    state = excluded.state, skip_reason = excluded.skip_reason,
                    error = excluded.error, output_json = excluded.output_json,
                    triggered = excluded.triggered, content_hash = excluded.content_hash,
                    low_quality = excluded.low_quality, mr1 = excluded.mr1,
                    complete = excluded.complete, basis = excluded.basis,
                    retries = excluded.retries
                 WHERE results.state IN ('queued', 'running')",
            )
            .bind(task_id)
            .bind(unit)
            .bind(step)
            .bind(row.model)
            .bind(row.from_model)
            .bind(row.state)
            .bind(row.skip_reason)
            .bind(row.error)
            .bind(row.output_json)
            .bind(row.triggered)
            .bind(row.content_hash)
            .bind(row.low_quality)
            .bind(row.mr1)
            .bind(row.complete)
            .bind(row.basis)
            .bind(row.retries)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn results(&self, task_id: &str) -> Result<Vec<(Slot, Update)>> {
        let rows = sqlx::query(
            "SELECT unit, step, model, from_model, state, skip_reason, error, output_json,
                    triggered, content_hash, low_quality, mr1, complete, basis, retries
             FROM results WHERE task_id = ?",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await?;
        let mut results = rows.iter().map(result_from).collect::<Result<Vec<_>>>()?;
        results.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(results)
    }
}

fn result_from(row: &SqliteRow) -> Result<(Slot, Update)> {
    let unit: String = row.try_get("unit")?;
    let step: String = row.try_get("step")?;
    let stored = StoredUpdate {
        model: row.try_get("model")?,
        from_model: row.try_get("from_model")?,
        state: row.try_get("state")?,
        skip_reason: row.try_get("skip_reason")?,
        error: row.try_get("error")?,
        output_json: row.try_get("output_json")?,
        triggered: row
            .try_get::<Option<String>, _>("triggered")?
            .unwrap_or_else(|| "[]".into()),
        content_hash: row.try_get("content_hash")?,
        low_quality: row.try_get("low_quality")?,
        mr1: row.try_get("mr1")?,
        complete: row.try_get("complete")?,
        basis: row.try_get("basis")?,
        retries: row.try_get("retries")?,
    };
    Ok((Slot::from_columns(&unit, &step)?, Update::try_from(stored)?))
}
