use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;

use apollo_domain::model::ModelName;

use super::SurrealStorage;
use super::dto::{ResultRow, SourceHeadRow, TaskRefRow};
use crate::dto::{OwnerScope, SourceHead, SourceStep, TaskRef};
use crate::error::Result;
use crate::store::TaskRefStore;

/// Every [`ResultRow`] of the tasks `$ids`, with an output only for `$models`.
const SOURCE_RESULTS: &str = "
    SELECT *, (IF model IN $models THEN output_json ELSE NONE END) AS output_json
    FROM results WHERE task_id IN $ids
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
            let results: Vec<ResultRow> = self
                .db
                .query(SOURCE_RESULTS)
                .bind(("ids", ids))
                .bind(("models", models.clone()))
                .await?
                .take(0)?;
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
            steps.extend(SourceStep::by_source(results));
        }
        Ok(steps)
    }
}
