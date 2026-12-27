use async_trait::async_trait;

use apollo_domain::slot::Slot;
use apollo_domain::value::Sample;

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::SampleRow;
use super::result::takes_writes;
use crate::Fence;
use crate::error::Result;
use crate::ext::SlotExt;
use crate::store::SampleStore;

/// Upserts `$rows` while the task `$task_id` takes the writes of a run;
/// returns whether it did. One statement, so the check and the writes are one
/// transaction. `touch` changes the task record every time, so a finish or a
/// delete of the task at the same moment conflicts with it instead of leaving
/// samples behind.
const APPEND_SAMPLES: &str = concat!(
    "{
    LET $task = (UPDATE type::record('tasks', $task_id) SET
        progressed = true, touch = rand::uuid()
        WHERE ",
    takes_writes!(),
    " RETURN id)[0];
    IF $task = NONE { RETURN false };
    FOR $row IN $rows {
        UPSERT type::record('samples', [$row.task_id, $row.unit, $row.step, $row.idx])
            CONTENT $row RETURN NONE;
    };
    RETURN true;
}"
);

#[async_trait]
impl SampleStore for SurrealStorage {
    async fn append_samples(
        &self, task_id: &str, slot: &Slot, mr1: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool> {
        if samples.is_empty() {
            return Ok(false);
        }
        let rows = samples
            .iter()
            .map(|sample| SampleRow::new(task_id, slot.columns(), mr1, sample))
            .collect::<Result<Vec<_>>>()?;
        let written = retry_conflicts(|| async {
            self.db
                .query(APPEND_SAMPLES)
                .bind(("rows", rows.clone()))
                .bind(("task_id", task_id.to_string()))
                .bind(("fence", fence.token().map(str::to_string)))
                .await?
                .take::<Option<bool>>(0)
        })
        .await?;
        Ok(written == Some(true))
    }

    async fn load_samples(
        &self, task_id: &str, slot: &Slot,
    ) -> Result<Vec<(Sample, Option<String>)>> {
        let (unit, step) = slot.columns();
        let rows: Vec<SampleRow> = self
            .db
            .query(format!(
                "SELECT {} FROM samples
                 WHERE task_id = $task_id AND unit = $unit AND step = $step ORDER BY idx",
                SampleRow::FIELDS
            ))
            .bind(("task_id", task_id.to_string()))
            .bind(("unit", unit))
            .bind(("step", step))
            .await?
            .take(0)?;
        rows.into_iter().map(SampleRow::into_sample).collect()
    }
}
