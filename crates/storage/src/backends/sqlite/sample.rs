use async_trait::async_trait;
use sqlx::sqlite::SqliteRow;
use sqlx::{QueryBuilder, Row};

use apollo_domain::slot::Slot;
use apollo_domain::value::{Classification, Sample};

use super::SqliteStorage;
use super::result::takes_writes;
use crate::Fence;
use crate::error::Result;
use crate::ext::{SlotExt, StoredIntExt};
use crate::store::SampleStore;

/// Doesn't advance the change marker.
const MARK_PROGRESSED: &str = concat!("UPDATE tasks SET progressed = 1 WHERE ", takes_writes!());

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
        let rows: Vec<_> = samples.iter().zip(outputs).collect();
        let mut tx = self.pool.begin().await?;
        // The first statement: it takes the write lock, so nothing changes the
        // task before the commit.
        let marked = sqlx::query(MARK_PROGRESSED)
            .bind(task_id)
            .bind(fence.token())
            .execute(&mut *tx)
            .await?;
        if marked.rows_affected() == 0 {
            return Ok(false); // dropping `tx` rolls it back
        }
        // SQLite takes at most 32,766 values in a statement.
        for rows in rows.chunks(1000) {
            let mut insert = QueryBuilder::new(
                "INSERT INTO samples
                    (task_id, unit, step, idx, start_secs, end_secs, output_json, mr1) ",
            );
            insert.push_values(rows, |mut row, (sample, output_json)| {
                row.push_bind(task_id)
                    .push_bind(&unit)
                    .push_bind(&step)
                    .push_bind(i64::from(sample.index))
                    .push_bind(sample.start)
                    .push_bind(sample.end)
                    .push_bind(output_json)
                    .push_bind(mr1);
            });
            insert.push(
                " ON CONFLICT(task_id, unit, step, idx) DO UPDATE SET
                    start_secs = excluded.start_secs, end_secs = excluded.end_secs,
                    output_json = excluded.output_json, mr1 = excluded.mr1",
            );
            insert.build().execute(&mut *tx).await?;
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
fn sample_from(row: &SqliteRow) -> Result<(Sample, Option<String>)> {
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
