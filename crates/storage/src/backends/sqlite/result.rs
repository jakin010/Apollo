use std::time::SystemTime;

use async_trait::async_trait;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use apollo_domain::SystemTimeExt;
use apollo_domain::slot::{Slot, Unit};

use super::SqliteStorage;
use crate::dto::{StoredUpdate, Update};
use crate::error::Result;
use crate::ext::{SlotExt, UnitExt};
use crate::store::ResultStore;
use crate::{Fence, Holder};

/// The task ?1 while it takes the writes of a run: it hasn't finished, and its
/// claim is ?2. When that is `NULL`, it only must not be deleted.
macro_rules! takes_writes {
    () => {
        "id = ?1 AND ((claim = ?2 AND state IN ('queued', 'processing'))
                      OR (?2 IS NULL AND state <> 'deleted'))"
    };
}
pub(super) use takes_writes;

/// ?4 holds the slots that the results stored after it finish. Those that had
/// finished before keep their result, so they are no progress. Returns who
/// holds the claim ?2.
pub(super) const MARK_CHANGED: &str = concat!(
    "UPDATE tasks SET changes = changes + 1, updated_at = ?3,
        progressed = progressed OR EXISTS (
            SELECT 1 FROM json_each(?4) AS slot
            WHERE NOT EXISTS (
                SELECT 1 FROM results
                WHERE results.task_id = ?1 AND results.unit = slot.value ->> 0
                  AND results.step = slot.value ->> 1
                  AND results.state NOT IN ('queued', 'running')))
     WHERE ",
    takes_writes!(),
    " RETURNING iif(?2 IS NULL, NULL, claimed_by)"
);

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
        let finished = Update::finished_slots(updates);
        let mut tx = self.pool.begin().await?;
        let Some(holder) = mark_changed(&mut tx, task_id, fence, &finished).await? else {
            return Ok(false); // dropping `tx` rolls it back
        };
        let made_by = holder
            .and_then(|holder| holder.parse::<Holder>().ok())
            .map(|holder| holder.server());
        for ((unit, step), row) in rows {
            // A finished slot keeps its result.
            sqlx::query(
                "INSERT INTO results
                    (task_id, unit, step, model, from_model, state, skip_reason, error,
                     output_json, triggered, content_hash, low_quality, mr1, complete, basis,
                     retries, made_by)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(task_id, unit, step) DO UPDATE SET
                    model = excluded.model, from_model = excluded.from_model,
                    state = excluded.state, skip_reason = excluded.skip_reason,
                    error = excluded.error, output_json = excluded.output_json,
                    triggered = excluded.triggered, content_hash = excluded.content_hash,
                    low_quality = excluded.low_quality, mr1 = excluded.mr1,
                    complete = excluded.complete, basis = excluded.basis,
                    retries = excluded.retries, made_by = excluded.made_by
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
            .bind(&made_by)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn clear_results(&self, task_id: &str, fence: Fence<'_>, units: &[Unit]) -> Result<bool> {
        if units.is_empty() {
            return Ok(false);
        }
        let units: Vec<String> = units.iter().map(UnitExt::column).collect();
        let mut tx = self.pool.begin().await?;
        if mark_changed(&mut tx, task_id, fence, &[]).await?.is_none() {
            return Ok(false); // dropping `tx` rolls it back
        }
        sqlx::query(
            "DELETE FROM results
             WHERE task_id = ? AND unit IN (SELECT value FROM json_each(?))",
        )
        .bind(task_id)
        .bind(serde_json::to_string(&units)?)
        .execute(&mut *tx)
        .await?;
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

/// Advances the task's change marker while it takes writes under `fence`, and
/// notes progress when `finished` holds a slot that hadn't finished. `None`
/// when it doesn't take them, else the stored holder of the claim `fence`. The
/// first statement of its transaction: it takes the write lock, so nothing
/// changes the task before the commit.
async fn mark_changed(
    tx: &mut SqliteConnection, task_id: &str, fence: Fence<'_>, finished: &[(String, String)],
) -> Result<Option<Option<String>>> {
    Ok(sqlx::query_scalar(MARK_CHANGED)
        .bind(task_id)
        .bind(fence.token())
        .bind(SystemTime::now().unix_secs())
        .bind(serde_json::to_string(finished)?)
        .fetch_optional(tx)
        .await?)
}

/// A result from its row of `results`.
pub(super) fn result_from(row: &SqliteRow) -> Result<(Slot, Update)> {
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
