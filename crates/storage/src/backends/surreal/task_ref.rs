use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;

use apollo_domain::model::ModelName;
use apollo_domain::slot::Slot;

use super::SurrealStorage;
use super::conflict::transaction_error;
use super::dto::{ResultRow, SampleRow, SourceHeadRow, TaskRefRow};
use crate::dto::{OwnerScope, SourceHead, SourceStep, TaskRef};
use crate::error::Result;
use crate::ext::SlotExt;
use crate::store::TaskRefStore;

/// Statement 2 returns every [`ResultRow`] of the tasks `$ids`, with an output
/// only for `$models`; statement 3 the [`SampleRow`]s of the results of
/// `$models`. In one transaction, so both see the same moment.
///
/// The samples are read by their id's range: a condition on a closure's
/// variable uses no index, so each result would read the whole table, and so
/// would `task_id IN $ids`.
const SOURCE_RESULTS: &str = "
    BEGIN TRANSACTION;
    LET $results = (
        SELECT *, (IF model IN $models THEN output_json ELSE NONE END) AS output_json
        FROM results WHERE task_id IN $ids
    );
    RETURN $results;
    RETURN array::flatten($results.filter(|$r| $r.model IN $models).map(|$r| (
        SELECT * FROM samples:[$r.task_id, $r.unit, $r.step, NONE]..=[
            $r.task_id, $r.unit, $r.step, ..
        ]
    )));
    COMMIT TRANSACTION;
";

#[async_trait]
impl TaskRefStore for SurrealStorage {
    async fn task_refs(&self, task_id: &str) -> Result<Vec<TaskRef>> {
        let rows: Vec<TaskRefRow> = self
            .db
            .query(
                "SELECT part, source_id, copy_json FROM task_refs
                 WHERE task_id = $id ORDER BY part",
            )
            .bind(("id", task_id.to_string()))
            .await?
            .take(0)?;
        rows.into_iter().map(|row| row.into_ref(task_id)).collect()
    }

    async fn source_ids(&self, task_id: &str, scope: &OwnerScope) -> Result<Vec<String>> {
        Ok(self
            .db
            .query(
                "SELECT VALUE key
                 FROM array::distinct((SELECT VALUE source_id FROM task_refs WHERE task_id = $id))
                    .map(|$source| type::record('tasks', $source))
                 WHERE $owner = NONE OR owner = $owner",
            )
            .bind(("id", task_id.to_string()))
            .bind(("owner", scope.owner().map(str::to_string)))
            .await?
            .take(0)?)
    }

    async fn source_heads(&self, ids: &[String]) -> Result<Vec<SourceHead>> {
        let rows: Vec<SourceHeadRow> = self
            .db
            .query(
                "SELECT key, owner, kind, state, profile,
                    (IF kind = 'classify' AND state != 'deleted'
                        THEN type::record('task_inputs', key).spec_json
                        ELSE NONE END) AS spec_json
                 FROM array::distinct($ids).map(|$id| type::record('tasks', $id))",
            )
            .bind(("ids", ids.to_vec()))
            .await?
            .take(0)?;
        rows.into_iter().map(SourceHead::try_from).collect()
    }

    async fn source_results(
        &self, ids: &[String], models: &[ModelName],
    ) -> Result<BTreeMap<String, Vec<SourceStep>>> {
        let ids: Vec<&String> = ids.iter().collect::<BTreeSet<_>>().into_iter().collect();
        let models: Vec<String> = models.iter().map(ToString::to_string).collect();
        let mut steps = BTreeMap::new();
        for ids in ids.chunks(SourceStep::SOURCES_PER_READ) {
            let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
            let mut found = self
                .db
                .query(SOURCE_RESULTS)
                .bind(("ids", ids))
                .bind(("models", models.clone()))
                .await?;
            if let Some(e) = transaction_error(found.take_errors()) {
                return Err(e.into());
            }
            let results: Vec<ResultRow> = found.take(2)?;
            let samples: Vec<SampleRow> = found.take(3)?;
            let results = results
                .into_iter()
                .map(|row| {
                    let source = row.task_id.clone();
                    let (slot, update) = row
                        .into_result()
                        .map_err(|e| e.while_reading(&source, "result"))?;
                    Ok((source, slot, update))
                })
                .collect::<Result<_>>()?;
            let samples = samples
                .into_iter()
                .map(|row| {
                    let source = row.task_id.clone();
                    let slot = Slot::from_columns(&row.unit, &row.step)?;
                    let sample = row
                        .into_sample()
                        .map_err(|e| e.while_reading(&source, "sample"))?;
                    Ok((source, slot, sample))
                })
                .collect::<Result<_>>()?;
            steps.extend(SourceStep::by_source(results, samples));
        }
        Ok(steps)
    }
}
