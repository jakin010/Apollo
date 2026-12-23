use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use apollo_domain::TaskState;
use apollo_domain::model::ModelName;
use apollo_domain::slot::Slot;
use apollo_domain::task::{RunProfile, TaskKind};

use super::SqliteStorage;
use super::result::result_from;
use super::sample::sample_from;
use crate::dto::{OwnerScope, SourceHead, SourceStep, TaskRef};
use crate::error::Result;
use crate::ext::SlotExt;
use crate::store::TaskRefStore;

#[async_trait]
impl TaskRefStore for SqliteStorage {
    async fn task_refs(&self, task_id: &str) -> Result<Vec<TaskRef>> {
        let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT part, source_id, copy_json FROM task_refs WHERE task_id = ? ORDER BY part",
        )
        .bind(task_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(part, source_id, copy)| {
                TaskRef::from_stored(task_id, part, source_id, copy.as_deref())
            })
            .collect()
    }

    async fn source_ids(&self, task_id: &str, scope: &OwnerScope) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM tasks
             WHERE id IN (SELECT source_id FROM task_refs WHERE task_id = ?)
                AND (? IS NULL OR owner = ?)",
        )
        .bind(task_id)
        .bind(scope.owner())
        .bind(scope.owner())
        .fetch_all(&self.pool)
        .await?)
    }

    async fn source_heads(&self, ids: &[String]) -> Result<Vec<SourceHead>> {
        let rows = sqlx::query(
            "SELECT id, owner, kind, state, profile,
                    CASE WHEN kind = 'classify' AND state != 'deleted' THEN
                        (SELECT spec_json FROM task_inputs WHERE task_id = tasks.id)
                    END AS spec_json
             FROM tasks WHERE id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(ids)?)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(head_from).collect()
    }

    async fn source_results(
        &self, ids: &[String], models: &[ModelName],
    ) -> Result<BTreeMap<String, Vec<SourceStep>>> {
        let ids: Vec<&String> = ids.iter().collect::<BTreeSet<_>>().into_iter().collect();
        let models = serde_json::to_string(models)?;
        let mut steps = BTreeMap::new();
        for ids in ids.chunks(SourceStep::SOURCES_PER_READ) {
            let ids = serde_json::to_string(ids)?;
            // Both reads see the same moment.
            let mut tx = self.pool.begin().await?;
            let results = sqlx::query(
                "SELECT task_id, unit, step, model, from_model, state, skip_reason, error,
                        CASE WHEN model IN (SELECT value FROM json_each(?))
                            THEN output_json END AS output_json,
                        triggered, content_hash, low_quality, mr1, complete, basis, retries
                 FROM results WHERE task_id IN (SELECT value FROM json_each(?))",
            )
            .bind(&models)
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?;
            let samples = sqlx::query(
                "SELECT s.task_id, s.unit, s.step, s.idx, s.start_secs, s.end_secs,
                        s.output_json, s.mr1
                 FROM results r JOIN samples s
                    ON s.task_id = r.task_id AND s.unit = r.unit AND s.step = r.step
                 WHERE r.task_id IN (SELECT value FROM json_each(?))
                    AND r.model IN (SELECT value FROM json_each(?))",
            )
            .bind(&ids)
            .bind(&models)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            let results = results
                .iter()
                .map(|row| {
                    let source: String = row.try_get("task_id")?;
                    let (slot, update) =
                        result_from(row).map_err(|e| e.while_reading(&source, "result"))?;
                    Ok((source, slot, update))
                })
                .collect::<Result<_>>()?;
            let samples = samples
                .iter()
                .map(|row| {
                    let source: String = row.try_get("task_id")?;
                    let slot = Slot::from_columns(row.try_get("unit")?, row.try_get("step")?)?;
                    let sample =
                        sample_from(row).map_err(|e| e.while_reading(&source, "sample"))?;
                    Ok((source, slot, sample))
                })
                .collect::<Result<_>>()?;
            steps.extend(SourceStep::by_source(results, samples));
        }
        Ok(steps)
    }
}

fn head_from(row: &SqliteRow) -> Result<SourceHead> {
    let id: String = row.try_get("id")?;
    let spec: Option<String> = row.try_get("spec_json")?;
    Ok(SourceHead {
        owner: row.try_get("owner")?,
        kind: row.try_get::<String, _>("kind")?.parse::<TaskKind>()?,
        state: row.try_get::<String, _>("state")?.parse::<TaskState>()?,
        profile: row.try_get::<String, _>("profile")?.parse::<RunProfile>()?,
        modality: SourceHead::modality_from_stored(&id, spec.as_deref())?,
        id,
    })
}
