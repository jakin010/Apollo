use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use apollo_domain::slot::Slot;
use apollo_domain::value::{Classification, Sample};

use super::SqliteStorage;
use crate::Fence;
use crate::error::Result;
use crate::ext::{SlotExt, StoredIntExt};
use crate::store::SampleStore;

#[async_trait]
impl SampleStore for SqliteStorage {
    async fn append_samples(
        &self, task_id: &str, slot: &Slot, mr1: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool> {
        if samples.is_empty() {
            return Ok(false);
        }
        let outputs = samples
            .iter()
            .map(|s| serde_json::to_string(&s.classification))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let (unit, step) = slot.columns();
        let mut tx = self.pool.begin().await?;
        for (sample, output_json) in samples.iter().zip(outputs) {
            // INSERT … SELECT … WHERE, so a fenced-out write inserts nothing.
            let res = sqlx::query(
                "INSERT INTO samples
                    (task_id, unit, step, idx, start_secs, end_secs, output_json, mr1)
                 SELECT ?, ?, ?, ?, ?, ?, ?, ?
                 WHERE EXISTS (SELECT 1 FROM tasks WHERE id = ? AND (? IS NULL OR claim = ?))
                 ON CONFLICT(task_id, unit, step, idx) DO UPDATE SET
                    start_secs = excluded.start_secs, end_secs = excluded.end_secs,
                    output_json = excluded.output_json, mr1 = excluded.mr1",
            )
            .bind(task_id)
            .bind(&unit)
            .bind(&step)
            .bind(i64::from(sample.index))
            .bind(sample.start)
            .bind(sample.end)
            .bind(output_json)
            .bind(mr1)
            .bind(task_id)
            .bind(fence.token())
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

    async fn load_samples(
        &self, task_id: &str, slot: &Slot,
    ) -> Result<Vec<(Sample, Option<String>)>> {
        let (unit, step) = slot.columns();
        let rows = sqlx::query(
            "SELECT idx, start_secs, end_secs, output_json, mr1 FROM samples
             WHERE task_id = ? AND unit = ? AND step = ? ORDER BY idx",
        )
        .bind(task_id)
        .bind(unit)
        .bind(step)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(sample_from).collect()
    }
}

/// A sample from its row of `samples`, and the `mr1` it was made under.
pub(super) fn sample_from(row: &SqliteRow) -> Result<(Sample, Option<String>)> {
    let output_json: String = row.try_get("output_json")?;
    let classification: Classification = serde_json::from_str(&output_json)?;
    let sample = Sample {
        index: row.try_get::<i64, _>("idx")?.stored()?,
        start: row.try_get("start_secs")?,
        end: row.try_get("end_secs")?,
        classification,
    };
    Ok((sample, row.try_get("mr1")?))
}
