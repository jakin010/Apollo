use std::fmt::Write as _;
use std::time::SystemTime;

use sqlx::Row;

use apollo_domain::{
    Input, Item, ItemState, ModelOutput, ModelResult, ModelState, SystemTimeExt, Task, TaskError,
    TaskState,
};

use super::SqliteStorage;
use super::bind::Bind;
use super::clock::now_ms;
use super::item::{triggered_from_json, triggered_to_json};
use crate::error::{Result, StorageError};
use crate::ext::{InputExt, StoredIntExt, TaskErrorExt};
use crate::legacy::ext::TaskExt;
use crate::{DeletedTask, Fence, Lease, TaskCursor, TaskPage, TaskQuery};

impl SqliteStorage {
    pub(super) async fn touch(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE tasks SET updated_at = ? WHERE id = ?")
            .bind(SystemTime::now().unix_secs())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Shared reconstruction used by `get_task` and `load_incomplete_tasks`.
    /// One read transaction, so it is the task as it was at one moment: never
    /// half of one deleted meanwhile.
    pub(super) async fn load_task(&self, id: &str) -> Result<Option<Task>> {
        let mut tx = self.pool.begin().await?;
        let Some(trow) = sqlx::query(
            "SELECT state, owner, metadata_json, request_id, created_at, updated_at, finished_at
             FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        let state = trow.try_get::<String, _>("state")?.parse::<TaskState>()?;
        let owner: Option<String> = trow.try_get("owner")?;
        let metadata_json: Option<String> = trow.try_get("metadata_json")?;
        let metadata = match metadata_json {
            Some(j) => serde_json::from_str(&j)?,
            None => Default::default(),
        };

        let irows = sqlx::query(
            "SELECT idx, input_json, models_json, pipeline, state, error, retries, content_hash,
                    stopped_by, pipeline_revision
             FROM items WHERE task_id = ? ORDER BY idx",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;

        let mut items = Vec::with_capacity(irows.len());
        for ir in irows {
            let idx: i64 = ir.try_get("idx")?;
            let input_json: String = ir.try_get("input_json")?;
            let models_json: String = ir.try_get("models_json")?;
            let ipipeline: Option<String> = ir.try_get("pipeline")?;
            let istate = ir.try_get::<String, _>("state")?.parse::<ItemState>()?;
            let ierror: Option<String> = ir.try_get("error")?;
            let iretries: i64 = ir.try_get("retries")?;
            let icontent_hash: Option<String> = ir.try_get("content_hash")?;
            let istopped_by: Option<String> = ir.try_get("stopped_by")?;
            let ipipeline_revision: Option<String> = ir.try_get("pipeline_revision")?;

            let input = serde_json::from_str(&input_json)?;
            let models: Vec<String> = serde_json::from_str(&models_json)?;

            // Baseline: every requested model is queued; overlay stored progress.
            let mut results = std::collections::BTreeMap::new();
            for label in &models {
                results.insert(label.clone(), ModelResult::queued());
            }
            let mrows = sqlx::query(
                "SELECT label, state, output_json, error, triggered_labels, low_quality,
                        config_revision
                 FROM model_results WHERE task_id = ? AND item_idx = ?",
            )
            .bind(id)
            .bind(idx)
            .fetch_all(&mut *tx)
            .await?;
            for mr in mrows {
                let label: String = mr.try_get("label")?;
                let mstate = mr.try_get::<String, _>("state")?.parse::<ModelState>()?;
                let output_json: Option<String> = mr.try_get("output_json")?;
                let merror: Option<String> = mr.try_get("error")?;
                let triggered: Option<String> = mr.try_get("triggered_labels")?;
                let output = match output_json {
                    Some(j) => Some(serde_json::from_str::<ModelOutput>(&j)?),
                    None => None,
                };
                results.insert(
                    label,
                    ModelResult {
                        state: mstate,
                        output,
                        error: merror.map(TaskError::from_stored),
                        triggered_labels: triggered_from_json(triggered)?,
                        low_quality: mr.try_get("low_quality")?,
                        config_revision: mr.try_get("config_revision")?,
                    },
                );
            }

            items.push(Item {
                input,
                models,
                pipeline: ipipeline,
                state: istate,
                results,
                error: ierror.map(TaskError::from_stored),
                retries: iretries.stored()?,
                content_hash: icontent_hash,
                stopped_by: istopped_by,
                pipeline_revision: ipipeline_revision,
            });
        }

        tx.commit().await?;
        Ok(Some(Task {
            id: id.to_string(),
            state,
            items,
            owner,
            metadata,
            request_id: trow.try_get("request_id")?,
            created_at: trow.try_get("created_at")?,
            updated_at: trow.try_get("updated_at")?,
            finished_at: trow.try_get("finished_at")?,
        }))
    }

    pub(super) async fn sqlite_create_task(
        &self, task: &Task, lease: Option<&Lease<'_>>, pin: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let ts = SystemTime::now().unix_secs();
        sqlx::query(concat!(
            "INSERT INTO tasks
                (id, state, attempts, created_at, updated_at, owner, metadata_json, request_id,
                 claim, claimed_by, lease_until, pin)
             VALUES (?, ?, 0, ?, ?, ?, ?, ?, ?, ?, CASE WHEN ? IS NULL THEN NULL ELSE ",
            now_ms!(),
            " + ? END, ?)"
        ))
        .bind(&task.id)
        .bind(task.state.as_str())
        .bind(ts)
        .bind(ts)
        .bind(task.owner.as_deref())
        .bind(task.metadata_json()?)
        .bind(task.request_id.as_deref())
        .bind(lease.map(|l| l.token))
        .bind(lease.map(Lease::holder))
        .bind(lease.map(|l| l.token))
        .bind(lease.map_or(0, Lease::ttl_ms))
        .bind(pin)
        .execute(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                StorageError::TaskExists(task.id.clone())
            }
            _ => e.into(),
        })?;

        for (idx, item) in task.items.iter().enumerate() {
            let input_json = serde_json::to_string(&item.input)?;
            let models_json = serde_json::to_string(&item.models)?;
            sqlx::query(
                "INSERT INTO items
                    (task_id, idx, input_json, models_json, pipeline, state, error, content_hash,
                     webhook_delivered)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
            )
            .bind(&task.id)
            .bind(idx as i64)
            .bind(&input_json)
            .bind(&models_json)
            .bind(item.pipeline.as_deref())
            .bind(item.state.as_str())
            .bind(item.error.as_ref().map(TaskError::to_json).transpose()?)
            .bind(item.content_hash.as_deref())
            .execute(&mut *tx)
            .await?;

            for (label, mr) in &item.results {
                let output_json = match &mr.output {
                    Some(o) => Some(serde_json::to_string(o)?),
                    None => None,
                };
                sqlx::query(
                    "INSERT INTO model_results
                        (task_id, item_idx, label, state, output_json, error,
                         triggered_labels, low_quality, config_revision)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&task.id)
                .bind(idx as i64)
                .bind(label)
                .bind(mr.state.as_str())
                .bind(output_json)
                .bind(mr.error.as_ref().map(TaskError::to_json).transpose()?)
                .bind(triggered_to_json(&mr.triggered_labels)?)
                .bind(mr.low_quality)
                .bind(mr.config_revision.as_deref())
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn sqlite_set_task_state(
        &self, id: &str, state: TaskState, fence: Fence<'_>,
    ) -> Result<bool> {
        let ts = SystemTime::now().unix_secs();
        let finished = state.is_terminal().then_some(ts);
        let res = sqlx::query(
            "UPDATE tasks SET state = ?, updated_at = ?, finished_at = ?
             WHERE id = ? AND state IN ('queued', 'processing') AND (? IS NULL OR claim = ?)",
        )
        .bind(state.as_str())
        .bind(ts)
        .bind(finished)
        .bind(id)
        .bind(fence.token())
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub(super) async fn sqlite_cancel_task_if_active(&self, id: &str) -> Result<bool> {
        let ts = SystemTime::now().unix_secs();
        let res = sqlx::query(
            "UPDATE tasks SET state = ?, updated_at = ?, finished_at = ?
             WHERE id = ? AND state IN ('queued', 'processing')",
        )
        .bind(TaskState::Cancelled.as_str())
        .bind(ts)
        .bind(ts)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub(super) async fn sqlite_find_task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM tasks WHERE request_id = ? AND owner IS ?
             ORDER BY created_at LIMIT 1",
        )
        .bind(request_id)
        .bind(owner)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub(super) async fn sqlite_list_tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
        let mut sql = String::from("SELECT id, created_at FROM tasks WHERE 1 = 1");
        let mut binds: Vec<Bind> = Vec::new();
        if let Some(owner) = &query.owner {
            sql.push_str(" AND owner IS ?");
            binds.push(Bind::Text(owner.clone()));
        }
        if query.states.is_empty() {
            // Tombstones only when asked for by name.
            sql.push_str(" AND state != ?");
            binds.push(Bind::Text(Some(TaskState::Deleted.as_str().into())));
        } else {
            let marks = vec!["?"; query.states.len()].join(", ");
            // Writing to a String cannot fail.
            let _ = write!(sql, " AND state IN ({marks})");
            binds.extend(
                query
                    .states
                    .iter()
                    .map(|s| Bind::Text(Some(s.as_str().into()))),
            );
        }
        if let Some(t) = query.created_after {
            sql.push_str(" AND created_at >= ?");
            binds.push(Bind::Int(t));
        }
        if let Some(t) = query.created_before {
            sql.push_str(" AND created_at < ?");
            binds.push(Bind::Int(t));
        }
        if let Some(c) = &query.after {
            sql.push_str(" AND (created_at < ? OR (created_at = ? AND id < ?))");
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Int(c.created_at));
            binds.push(Bind::Text(Some(c.id.clone())));
        }
        let limit = query.limit.max(1);
        // One extra row tells whether another page follows.
        let _ = write!(
            sql,
            " ORDER BY created_at DESC, id DESC LIMIT {}",
            limit + 1
        );

        // Assembled from fixed fragments and `?` placeholders only; every value
        // is bound.
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for b in binds {
            q = match b {
                Bind::Text(v) => q.bind(v),
                Bind::Int(v) => q.bind(v),
            };
        }
        let rows = q.fetch_all(&self.pool).await?;
        let more = rows.len() > limit;
        let mut page = TaskPage::default();
        let mut last = None;
        for r in rows.into_iter().take(limit) {
            let id: String = r.try_get("id")?;
            if let Some(task) = self.load_task(&id).await?
                && query.lists(task.state)
            {
                page.tasks.push(task);
            }
            last = Some(TaskCursor {
                created_at: r.try_get("created_at")?,
                id,
            });
        }
        if more {
            page.next = last;
        }
        Ok(page)
    }

    pub(super) async fn sqlite_delete_task(&self, id: &str) -> Result<Option<DeletedTask>> {
        // `BEGIN IMMEDIATE`: the write lock from the start, so nothing
        // changes the task between the reads and the writes.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM tasks WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(state) = state else {
            return Ok(None);
        };
        if state == TaskState::Deleted.as_str() {
            return Ok(Some(DeletedTask::default()));
        }
        let items: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT input_json, content_hash FROM items WHERE task_id = ?")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        // Children first: the cascades would do it, but this doesn't depend
        // on them.
        for stmt in [
            "DELETE FROM frames WHERE task_id = ?",
            "DELETE FROM model_results WHERE task_id = ?",
            "DELETE FROM items WHERE task_id = ?",
        ] {
            sqlx::query(stmt).bind(id).execute(&mut *tx).await?;
        }
        sqlx::query(
            "UPDATE tasks SET state = ?, metadata_json = NULL, claim = NULL, claimed_by = NULL,
                lease_until = NULL, pin = NULL, finished_at = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(TaskState::Deleted.as_str())
        .bind(SystemTime::now().unix_secs())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let mut hashes: Vec<&str> = items.iter().filter_map(|(_, h)| h.as_deref()).collect();
        hashes.sort_unstable();
        hashes.dedup();
        let mut cache_entries = 0;
        if !hashes.is_empty() {
            let hashes = serde_json::to_string(&hashes)?;
            for stmt in [
                "DELETE FROM url_cache WHERE content_hash IN (SELECT value FROM json_each(?))",
                "DELETE FROM cache WHERE content_hash IN (SELECT value FROM json_each(?))",
            ] {
                cache_entries += sqlx::query(stmt)
                    .bind(&hashes)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
            }
        }
        tx.commit().await?;
        Ok(Some(DeletedTask {
            deleted_now: true,
            uploads: items
                .iter()
                .filter_map(|(input, _)| Input::stored_upload_path(input))
                .collect(),
            cache_entries,
        }))
    }

    pub(super) async fn sqlite_count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>> {
        let rows = sqlx::query("SELECT state, COUNT(*) AS n FROM tasks GROUP BY state")
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let state = r.try_get::<String, _>("state")?.parse::<TaskState>()?;
            let n: i64 = r.try_get("n")?;
            out.push((state, n as u64));
        }
        Ok(out)
    }

    pub(super) async fn sqlite_load_incomplete_tasks(&self) -> Result<Vec<Task>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE state IN ('queued', 'processing') ORDER BY created_at",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut tasks = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = self.load_task(&id).await? {
                tasks.push(t);
            }
        }
        Ok(tasks)
    }

    pub(super) async fn sqlite_increment_attempts(&self, id: &str) -> Result<u32> {
        let n: i64 = sqlx::query_scalar(
            "UPDATE tasks SET attempts = attempts + 1, updated_at = ? WHERE id = ? RETURNING attempts",
        )
        .bind(SystemTime::now().unix_secs())
        .bind(id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n as u32)
    }

    pub(super) async fn sqlite_purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        let res =
            sqlx::query("DELETE FROM tasks WHERE state IN ('completed', 'failed', 'cancelled', 'deleted') AND updated_at < ?")
                .bind(cutoff_unix_secs)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected())
    }
}
