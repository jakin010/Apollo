use std::time::SystemTime;

use async_trait::async_trait;

use apollo_domain::SystemTimeExt;
use apollo_domain::slot::{Slot, Unit};

use super::SurrealStorage;
use super::conflict::retry_conflicts;
use super::dto::ResultRow;
use crate::Fence;
use crate::dto::Update;
use crate::error::Result;
use crate::ext::UnitExt;
use crate::store::ResultStore;

/// Writes `$rows` to the task `$task_id` while its claim is `$fence`, and
/// bumps its change marker once; returns whether it did. One statement, so the
/// check and the writes are one transaction. A slot that has finished keeps
/// its result.
const WRITE_BATCH: &str = "
    IF type::record('tasks', $task_id).id != NONE
        AND ($fence = NONE OR type::record('tasks', $task_id).claim = $fence) {
        FOR $row IN $rows {
            LET $slot = type::record('results', [$row.task_id, $row.unit, $row.step]);
            IF $slot.state IN [NONE, 'queued', 'running'] {
                UPSERT $slot CONTENT $row RETURN NONE;
            };
        };
        UPDATE type::record('tasks', $task_id) SET changes += 1, updated_at = $ts RETURN NONE;
        true
    } ELSE { false }
";

/// Removes the results of the units `$units` of the task `$task_id`, fenced
/// and marked as [`WRITE_BATCH`] is. The write to the task record makes a
/// delete of the task at the same moment conflict with it.
const CLEAR_RESULTS: &str = "
    IF type::record('tasks', $task_id).id != NONE
        AND ($fence = NONE OR type::record('tasks', $task_id).claim = $fence) {
        DELETE results WHERE task_id = $task_id AND unit IN $units RETURN NONE;
        UPDATE type::record('tasks', $task_id) SET changes += 1, updated_at = $ts RETURN NONE;
        true
    } ELSE { false }
";

#[async_trait]
impl ResultStore for SurrealStorage {
    async fn write_batch(
        &self, task_id: &str, fence: Fence<'_>, updates: &[(Slot, Update)],
    ) -> Result<bool> {
        if updates.is_empty() {
            return Ok(false);
        }
        let rows = updates
            .iter()
            .map(|(slot, update)| ResultRow::new(task_id, slot, update))
            .collect::<Result<Vec<_>>>()?;
        let written = retry_conflicts(|| async {
            self.db
                .query(WRITE_BATCH)
                .bind(("rows", rows.clone()))
                .bind(("task_id", task_id.to_string()))
                .bind(("fence", fence.token().map(str::to_string)))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?
                .take::<Option<bool>>(0)
        })
        .await?;
        Ok(written == Some(true))
    }

    async fn clear_results(&self, task_id: &str, fence: Fence<'_>, units: &[Unit]) -> Result<bool> {
        if units.is_empty() {
            return Ok(false);
        }
        let units: Vec<String> = units.iter().map(UnitExt::column).collect();
        let cleared = retry_conflicts(|| async {
            self.db
                .query(CLEAR_RESULTS)
                .bind(("units", units.clone()))
                .bind(("task_id", task_id.to_string()))
                .bind(("fence", fence.token().map(str::to_string)))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?
                .take::<Option<bool>>(0)
        })
        .await?;
        Ok(cleared == Some(true))
    }

    async fn results(&self, task_id: &str) -> Result<Vec<(Slot, Update)>> {
        let rows: Vec<ResultRow> = self
            .db
            .query(format!(
                "SELECT {} FROM results WHERE task_id = $task_id",
                ResultRow::FIELDS
            ))
            .bind(("task_id", task_id.to_string()))
            .await?
            .take(0)?;
        let mut results = rows
            .into_iter()
            .map(ResultRow::into_result)
            .collect::<Result<Vec<_>>>()?;
        results.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(results)
    }
}
