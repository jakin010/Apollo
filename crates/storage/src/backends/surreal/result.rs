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
use crate::ext::{IndexedResultsExt, UnitExt};
use crate::store::ResultStore;

/// Whether a task takes the writes of a run: it is held, by the claim `$fence`
/// unless that is `NONE`.
macro_rules! takes_writes {
    () => {
        "state = 'processing' AND ($fence = NONE OR claim = $fence)"
    };
}
pub(super) use takes_writes;

/// Writes `$rows` to the task `$task_id` while it takes them, and bumps its
/// change marker once; returns whether it did. One statement, so the check and
/// the writes are one transaction. A slot that has finished keeps its result.
///
/// `$finished` holds the slots that `$rows` finish. It is compared with the
/// stored results before they change: a slot that had finished is no progress.
/// Who made the results is read from the holder of the claim, as
/// [`Holder`](crate::Holder) reads its text.
const WRITE_BATCH: &str = concat!(
    "{
    LET $task = (UPDATE type::record('tasks', $task_id) SET
        progressed = progressed OR $finished.any(|$slot|
            type::record('results', [$task_id, $slot[0], $slot[1]]).state
                IN [NONE, 'queued', 'running']),
        changes += 1, updated_at = $ts
        WHERE ",
    takes_writes!(),
    " RETURN claimed_by)[0];
    IF $task = NONE { RETURN false };
    LET $holder = $task.claimed_by ?? '';
    LET $made_by = IF $fence != NONE
        AND string::matches($holder, /^(main|helper):.+\\/[^\\/]+$/) {
        string::replace($holder, /\\/[^\\/]+$/, '')
    } ELSE { NONE };
    FOR $row IN $rows {
        LET $slot = type::record('results', [$row.task_id, $row.unit, $row.step]);
        IF $slot.state IN [NONE, 'queued', 'running'] {
            UPSERT $slot CONTENT object::extend($row, { made_by: $made_by }) RETURN NONE;
        };
    };
    RETURN true;
}"
);

/// Removes the results of the units `$units` of the task `$task_id`, under the
/// same condition as [`WRITE_BATCH`]. The write to the task record makes a
/// finish or a delete of the task at the same moment conflict with it.
const CLEAR_RESULTS: &str = concat!(
    "{
    LET $task = (UPDATE type::record('tasks', $task_id) SET changes += 1, updated_at = $ts
        WHERE ",
    takes_writes!(),
    " RETURN id)[0];
    IF $task = NONE { RETURN false };
    DELETE results WHERE task_id = $task_id AND unit IN $units RETURN NONE;
    RETURN true;
}"
);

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
        let finished = Update::finished_slots(updates);
        let written = retry_conflicts(|| async {
            self.db
                .query(WRITE_BATCH)
                .bind(("rows", rows.clone()))
                .bind(("finished", finished.clone()))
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
            .take_rows(0)?;
        let mut results = rows
            .into_iter()
            .map(|row| {
                row.into_result()
                    .map_err(|e| e.while_reading(task_id, "result"))
            })
            .collect::<Result<Vec<_>>>()?;
        results.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(results)
    }
}
