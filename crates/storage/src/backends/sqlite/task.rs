use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use apollo_domain::privacy::SecretId;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{RunProfile, Task, TaskKind};
use apollo_domain::{Input, SystemTimeExt, TaskError, TaskState, TextOutput};

use super::SqliteStorage;
use super::bind::Bind;
use super::clean_up::{waiting_columns, waiting_from};
use super::clock::now_ms;
use crate::dto::{
    CancelAsked, DeletedTask, Finish, Finished, NewJudge, NewTask, RequestMatch, TaskCursor,
    TaskInput, TaskPage, TaskQuery, TaskSpec, TaskStart,
};
use crate::error::{Result, StorageError};
use crate::ext::{InputExt, StoredIntExt, TaskErrorExt, TaskExt, TextOutputExt};
use crate::store::TaskStore;
use crate::{Delivery, Fence, Lease, TaskLease};

/// A task that a finish may end. Binds the fence's token twice, and whether the
/// claim must have run out.
macro_rules! finishable {
    () => {
        concat!(
            "state = 'processing' AND (? IS NULL OR claim = ?)
                 AND (NOT ? OR lease_until < ",
            now_ms!(),
            ")"
        )
    };
}

const REQUEST_CANCEL: &str = concat!(
    "UPDATE tasks SET cancel_requested = 1, updated_at = ?
     WHERE id = ? AND state IN ('queued', 'processing') RETURNING state, ",
    waiting_columns!()
);

/// The columns [`task_from`] reads.
const TASK_COLUMNS: &str = "id, kind, owner, request_id, request_hash, state, revision, profile,
    metadata_json, attempts, error, threshold_version, created_at, updated_at, finished_at,
    judge, class, deadline_at, place";

/// The assignments that make a row of `tasks` a tombstone; binds the time now.
/// A Judge's request hash is keyed, so it stays.
pub(super) const SET_TOMBSTONE: &str = "state = 'deleted',
    request_hash = CASE kind WHEN 'judge' THEN request_hash END,
    metadata_json = NULL, error = NULL, threshold_version = NULL, claim = NULL,
    claimed_by = NULL, lease_until = NULL, pin = NULL, deadline_at = NULL,
    place = 'any', queued_at = NULL, progressed = 0, run_on = NULL,
    finished_at = NULL, updated_at = ?";

impl SqliteStorage {
    /// Stores a new task, its input and its refs in one transaction.
    async fn insert_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, start: &TaskStart,
    ) -> Result<()> {
        let ms = |time: Duration| time.as_millis() as i64;
        let ts = SystemTime::now().unix_secs();
        let finished = start.state.is_terminal().then_some(ts);
        // `BEGIN IMMEDIATE`: no delete of a source lands between the reads of
        // its state and the commit.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(concat!(
            "INSERT INTO tasks
                (id, kind, owner, request_id, request_hash, state, revision, profile,
                 metadata_json, attempts, error, threshold_version, claim, claimed_by,
                 lease_until, pin, created_at, updated_at, finished_at, judge, class,
                 subject_key_hash, secret_id, place, run_on, started, queued_at, deadline_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ",
            // Each sum is `NULL` when `NULL` is bound.
            now_ms!(),
            " + ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ",
            now_ms!(),
            ", ",
            now_ms!(),
            " + ?)"
        ))
        .bind(&task.id)
        .bind(task.kind.as_str())
        .bind(task.owner.as_deref())
        .bind(task.request_id.as_deref())
        .bind(task.request_hash.as_deref())
        .bind(start.state.as_str())
        .bind(&task.revision)
        .bind(task.profile.as_str())
        .bind(task.metadata_json()?)
        .bind(i64::from(start.attempts))
        .bind(task.error.as_ref().map(TaskError::to_json).transpose()?)
        .bind(task.threshold_version_column()?)
        .bind(start.claim.as_deref())
        .bind(start.holder.as_deref())
        .bind(start.lease_for.map(ms))
        .bind(start.pin.as_deref())
        .bind(ts)
        .bind(ts)
        .bind(finished)
        .bind(task.judge.as_ref().map(JudgeName::as_str))
        .bind(task.class.as_str())
        .bind(judge.map(|j| j.subject_key_hash.as_str()))
        .bind(judge.map(|j| j.secret_id.as_str()))
        .bind(&start.place)
        .bind(start.run_on.as_deref())
        .bind(start.started)
        .bind(start.deadline.map(ms))
        .execute(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                // SQLite names the key: `tasks.id`, or the request id's
                // columns.
                if d.message().contains("tasks.id") {
                    StorageError::TaskExists(task.id.clone())
                } else {
                    StorageError::RequestExists(task.request_id.clone().unwrap_or_default())
                }
            }
            _ => e.into(),
        })?;
        sqlx::query(
            "INSERT INTO task_inputs (task_id, spec_json, passthrough_json) VALUES (?, ?, ?)",
        )
        .bind(&task.id)
        .bind(input.spec_json()?)
        .bind(input.passthrough_json()?)
        .execute(&mut *tx)
        .await?;
        for source in judge.map_or(&[][..], |j| &j.refs) {
            sqlx::query(
                "INSERT INTO task_refs (task_id, part, source_id, copy_json)
                 VALUES (?, ?, ?, CASE
                     WHEN EXISTS (SELECT 1 FROM tasks WHERE id = ? AND state = 'deleted')
                     THEN NULL ELSE ? END)",
            )
            .bind(&task.id)
            .bind(i64::from(source.part))
            .bind(&source.source_id)
            .bind(&source.source_id)
            .bind(source.copy_json()?)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl TaskStore for SqliteStorage {
    async fn create_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, lease: Option<&Lease<'_>>,
        pin: Option<&str>,
    ) -> Result<()> {
        let start = TaskStart::from_task(task, judge, lease, pin);
        self.insert_task(task, input, judge, &start).await
    }

    async fn store_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, new: &NewTask,
        lease: Option<&TaskLease<'_>>,
    ) -> Result<Duration> {
        let ends_in = new.ends_in(judge);
        let start = TaskStart::from_new(new, ends_in, lease);
        self.insert_task(task, input, judge, &start).await?;
        Ok(ends_in)
    }

    async fn get_task(&self, id: &str) -> Result<Option<Task>> {
        let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| task_from(&row))
            .transpose()
    }

    async fn task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<RequestMatch>> {
        // `owner IS ?` would use neither partial unique index, so each owner
        // case names its own.
        let query = match owner {
            Some(owner) => sqlx::query(
                "SELECT id, kind, state, request_hash, secret_id FROM tasks
                 WHERE owner = ? AND request_id = ?",
            )
            .bind(owner),
            None => sqlx::query(
                "SELECT id, kind, state, request_hash, secret_id FROM tasks
                 WHERE owner IS NULL AND request_id = ?",
            ),
        };
        query
            .bind(request_id)
            .fetch_optional(&self.pool)
            .await?
            .map(|row| request_match_from(&row))
            .transpose()
    }

    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
        let mut sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE 1 = 1");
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
        let tasks = rows
            .iter()
            .take(limit)
            .map(task_from)
            .collect::<Result<Vec<_>>>()?;
        let next = tasks.last().filter(|_| more).map(|task| TaskCursor {
            created_at: task.created_at,
            id: task.id.clone(),
        });
        Ok(TaskPage { tasks, next })
    }

    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT state, COUNT(*) FROM tasks GROUP BY state")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|(state, n)| Ok((state.parse::<TaskState>()?, n.stored()?)))
            .collect()
    }

    async fn set_task_state(&self, id: &str, state: TaskState, fence: Fence<'_>) -> Result<bool> {
        if state.is_terminal() {
            return Err(StorageError::terminal_state(state));
        }
        let res = sqlx::query(
            "UPDATE tasks SET state = ?, updated_at = ?
             WHERE id = ? AND state IN ('queued', 'processing') AND (? IS NULL OR claim = ?)",
        )
        .bind(state.as_str())
        .bind(SystemTime::now().unix_secs())
        .bind(id)
        .bind(fence.token())
        .bind(fence.token())
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    async fn request_cancel(&self, id: &str) -> Result<CancelAsked> {
        let marked = sqlx::query(REQUEST_CANCEL)
            .bind(SystemTime::now().unix_secs())
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = marked else {
            return Ok(CancelAsked::Over);
        };
        CancelAsked::from_stored(row.try_get("state")?, || waiting_from(&row))
    }

    async fn finish_task(
        &self, id: &str, fence: Fence<'_>, delivery: Delivery<'_>, finish: &Finish,
    ) -> Result<Finished> {
        let state = finish.state;
        if !matches!(
            state,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled
        ) {
            return Err(StorageError::not_a_finish(state));
        }
        let error = finish.error_json()?;
        let threshold_version = Task::threshold_version_to_column(finish.threshold_version)?;
        let judgement = finish.judgement_json()?;
        let (delivered, target, holder, ttl) = delivery.parts();
        let ts = SystemTime::now().unix_secs();
        let mut tx = self.pool.begin().await?;
        // The conditional update first: it takes the write lock also when it
        // changes nothing, so no other finish, claim, cancel or delete lands
        // before the commit, nor before the reason is read.
        let finished = sqlx::query(concat!(
            "UPDATE tasks SET state = ?, error = ?, threshold_version = ?, finished_at = ?,
                 updated_at = ?, changes = changes + 1
             WHERE id = ? AND ",
            finishable!(),
            " AND (NOT ? OR cancel_requested = 0)
                 AND (? IS NULL OR ? = (SELECT COUNT(*) FROM task_refs
                     WHERE task_id = tasks.id AND copy_json IS NOT NULL))",
        ))
        .bind(state.as_str())
        .bind(error)
        .bind(threshold_version)
        .bind(ts)
        .bind(ts)
        .bind(id)
        .bind(fence.token())
        .bind(fence.token())
        .bind(finish.if_lapsed)
        .bind(finish.unless_cancelled)
        .bind(finish.copies)
        .bind(finish.copies)
        .execute(&mut *tx)
        .await?;
        if finished.rows_affected() == 0 {
            // `None` when the task isn't held.
            let cancel_requested: Option<bool> = sqlx::query_scalar(concat!(
                "SELECT cancel_requested FROM tasks WHERE id = ? AND ",
                finishable!(),
            ))
            .bind(id)
            .bind(fence.token())
            .bind(fence.token())
            .bind(finish.if_lapsed)
            .fetch_optional(&mut *tx)
            .await?;
            tx.rollback().await?;
            return Ok(match cancel_requested {
                None => Finished::NotHeld,
                Some(true) if finish.unless_cancelled => Finished::CancelRequested,
                Some(_) => Finished::CopyGone,
            });
        }
        if let Some(judgement) = judgement {
            sqlx::query(
                "INSERT INTO judgements (task_id, judgement_json, created_at) VALUES (?, ?, ?)",
            )
            .bind(id)
            .bind(judgement)
            .bind(ts)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(concat!(
            "INSERT INTO outbox (task_id, state, target, claim, claim_until, delivered, created_at)
             VALUES (?, ?, ?, ?, CASE WHEN ? IS NULL THEN NULL ELSE ",
            now_ms!(),
            " + ? END, ?, ?)"
        ))
        .bind(id)
        .bind(state.as_str())
        .bind(target)
        .bind(holder)
        .bind(holder)
        .bind(ttl.as_millis() as i64)
        .bind(delivered)
        .bind(ts)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Finished::Written)
    }

    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>> {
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
        let entombed = state == TaskState::Deleted.as_str();
        let spec: Option<String> =
            sqlx::query_scalar("SELECT spec_json FROM task_inputs WHERE task_id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let mut hashes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT content_hash FROM results
             WHERE task_id = ? AND content_hash IS NOT NULL",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let texts: Vec<String> = sqlx::query_scalar(
            r#"SELECT output_json FROM results
             WHERE task_id = ? AND output_json GLOB '{"Text":*'"#,
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        hashes.extend(
            texts
                .iter()
                .flat_map(|json| TextOutput::stored_content_hashes(json)),
        );
        // Its own texts too: `clear_results` may have removed the results that
        // named them.
        hashes.extend(
            spec.iter()
                .flat_map(|json| TaskSpec::stored_content_hashes(id, json)),
        );
        // The tombstone keeps its row, so the cascades don't remove these.
        let mut removed = 0;
        for stmt in [
            "DELETE FROM samples WHERE task_id = ?",
            "DELETE FROM results WHERE task_id = ?",
            "DELETE FROM task_inputs WHERE task_id = ?",
            "DELETE FROM outbox WHERE task_id = ?",
            "DELETE FROM judgements WHERE task_id = ?",
            "DELETE FROM task_refs WHERE task_id = ?",
            // What the judges it is a source of copied from it.
            "UPDATE task_refs SET copy_json = NULL
             WHERE source_id = ? AND copy_json IS NOT NULL",
        ] {
            removed += sqlx::query(stmt)
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        if !entombed {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE tasks SET {SET_TOMBSTONE} WHERE id = ?"
            )))
            .bind(SystemTime::now().unix_secs())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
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
            deleted_now: !entombed || removed > 0,
            uploads: spec
                .as_deref()
                .and_then(Input::stored_upload_path)
                .into_iter()
                .collect(),
            cache_entries,
        }))
    }

    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        // Every row the task owns cascades. The copies judges have of it stay.
        let res = sqlx::query(
            "DELETE FROM tasks
             WHERE state IN ('completed', 'failed', 'cancelled', 'deleted') AND updated_at < ?",
        )
        .bind(cutoff_unix_secs)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }
}

fn request_match_from(row: &SqliteRow) -> Result<RequestMatch> {
    let state: TaskState = row.try_get::<String, _>("state")?.parse()?;
    let task_id: String = row.try_get("id")?;
    let secret_id = row
        .try_get::<Option<String>, _>("secret_id")?
        .map(SecretId::try_from)
        .transpose()
        .map_err(|_| StorageError::unreadable(&task_id, "secret id"))?;
    Ok(RequestMatch {
        task_id,
        kind: row.try_get::<String, _>("kind")?.parse()?,
        deleted: state == TaskState::Deleted,
        request_hash: row.try_get("request_hash")?,
        secret_id,
    })
}

/// A task from its row of [`TASK_COLUMNS`], without results.
fn task_from(row: &SqliteRow) -> Result<Task> {
    let id: String = row.try_get("id")?;
    let kind: String = row.try_get("kind")?;
    let profile: String = row.try_get("profile")?;
    let metadata: Option<String> = row.try_get("metadata_json")?;
    let error: Option<String> = row.try_get("error")?;
    let threshold_version: Option<i64> = row.try_get("threshold_version")?;
    let judge: Option<String> = row.try_get("judge")?;
    let class: String = row.try_get("class")?;
    let place: String = row.try_get("place")?;
    let deadline_at: Option<i64> = row.try_get("deadline_at")?;
    let attempts: i64 = row.try_get("attempts")?;
    Ok(Task {
        kind: kind.parse::<TaskKind>()?,
        state: row.try_get::<String, _>("state")?.parse()?,
        owner: row.try_get("owner")?,
        request_id: row.try_get("request_id")?,
        request_hash: row.try_get("request_hash")?,
        revision: row.try_get("revision")?,
        profile: profile.parse::<RunProfile>()?,
        class: class.parse()?,
        place: place.parse()?,
        judge: judge.map(JudgeName::try_from).transpose()?,
        deadline_at: deadline_at.map(Task::deadline_from_stored),
        metadata: Task::metadata_from_stored(&id, metadata.as_deref())?,
        results: Vec::new(),
        field_names: Vec::new(),
        judgement: None,
        stopped_by: None,
        threshold_version: threshold_version.map(i64::stored).transpose()?,
        error: error.map(TaskError::from_stored),
        attempts: attempts.stored()?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        finished_at: row.try_get("finished_at")?,
        id,
    })
}
