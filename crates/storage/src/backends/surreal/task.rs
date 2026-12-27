use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use surrealdb::types::Value;

use apollo_domain::task::Task;
use apollo_domain::{Input, SystemTimeExt, TaskError, TaskState, TextOutput};

use super::SurrealStorage;
use super::clean_up::waiting_fields;
use super::conflict::{jitter_ms, retry_conflicts, transaction_error};
use super::dto::{
    CreateNonceRow, DataRemovedRow, EntombedRow, FoundWaitingRow, RequestRow, StateCountRow,
    StateRow, TaskRefRow, TaskRow,
};
use crate::dto::{
    CancelAsked, DeletedTask, Finish, Finished, NewJudge, NewTask, RequestMatch, TaskCursor,
    TaskInput, TaskPage, TaskQuery, TaskSpec, TaskStart,
};
use crate::error::{Result, StorageError};
use crate::ext::{
    IndexedResultsExt, InputExt, StoredIntExt, SurrealErrorExt, TaskErrorExt, TaskExt,
    TextOutputExt, decode,
};
use crate::store::TaskStore;
use crate::{Delivery, Fence, Lease, TaskLease};

/// Conditional on the state, so a task that has just finished is never touched.
const REQUEST_CANCEL: &str = concat!(
    "UPDATE type::record('tasks', $id) SET cancel_requested = true, updated_at = $ts
     WHERE state IN ['queued', 'processing'] RETURN state, ",
    waiting_fields!()
);

/// A task, its input and its refs to sources (`$refs`, none for a Classify),
/// in one transaction. The schema computes `anonymous_request`.
///
/// It writes the record of every source that is still stored, so a delete of
/// one at the same moment conflicts with it instead of leaving a copy behind.
const CREATE_TASK: &str = "
    BEGIN TRANSACTION;
    CREATE type::record('tasks', $id) SET
        key = $id, kind = $kind, owner = $owner, request_id = $request_id,
        request_hash = $request_hash, state = $state, revision = $revision,
        profile = $profile, metadata_json = $metadata, judge = $judge,
        class = $class, subject_key_hash = $subject_key_hash, secret_id = $secret_id,
        deadline_at = IF $deadline = NONE THEN NONE ELSE time::now() + $deadline END,
        place = $place, run_on = $run_on, queued_at = time::now(), started = $started,
        progressed = false, cancel_requested = false, attempts = $attempts, error = $error,
        threshold_version = $threshold_version, claim = $claim, claimed_by = $holder,
        lease_until = IF $lease_for = NONE THEN NONE ELSE time::now() + $lease_for END,
        pin = $pin, changes = 0, created_at = $ts, updated_at = $ts, finished_at = $finished,
        create_nonce = $nonce
        RETURN NONE;
    CREATE type::record('task_inputs', $id) SET
        task_id = $id, spec_json = $spec, passthrough_json = $passthrough
        RETURN NONE;
    IF array::len($refs) > 0 {
        LET $sources = array::distinct($refs.source_id).map(|$s| type::record('tasks', $s));
        UPDATE $sources SET touch = rand::uuid() WHERE state != NONE RETURN NONE;
        LET $deleted = (SELECT VALUE key FROM $sources WHERE state = 'deleted');
        INSERT INTO task_refs (
            SELECT [$id, part] AS id, $id AS task_id, part, source_id,
                (IF source_id IN $deleted THEN NONE ELSE copy_json END) AS copy_json
            FROM $refs
        ) RETURN NONE;
    };
    COMMIT TRANSACTION;
";

/// Finishes the task `$id` if it is held, its claim is `$fence` and the
/// finish's conditions hold, and writes its judgement and its FINISHED outbox
/// record. Returns the [`Finished`] it came to, by name. One statement, so the
/// checks and the writes are one transaction.
///
/// It writes the refs whose copies it counted: a delete of a source at the same
/// moment writes them too, so the two conflict and one of them runs again.
const FINISH_TASK: &str = "{
    LET $task = type::record('tasks', $id);
    IF $task.state != 'processing'
        OR ($fence != NONE AND $task.claim != $fence)
        OR ($if_lapsed AND !($task.lease_until < time::now())) { RETURN 'not_held' };
    IF $unless_cancelled AND $task.cancel_requested { RETURN 'cancel_requested' };
    IF $copies != NONE {
        LET $kept = (SELECT VALUE id FROM task_refs WHERE task_id = $id AND copy_json != NONE);
        IF array::len($kept) != $copies { RETURN 'copy_gone' };
        UPDATE $kept SET touch = rand::uuid() RETURN NONE;
    };
    UPDATE $task SET state = $state, error = $error, threshold_version = $threshold_version,
        finished_at = $ts, updated_at = $ts, changes += 1
        RETURN NONE;
    IF $judgement != NONE {
        CREATE type::record('judgements', $id) SET
            task_id = $id, judgement_json = $judgement, created_at = $ts
            RETURN NONE;
    };
    CREATE type::record('outbox', $id) SET
        task_id = $id, state = $state, target = $target, claim = $holder,
        claim_until = IF $holder = NONE THEN NONE ELSE time::now() + $ttl END,
        delivered = $delivered, created_at = $ts
        RETURN NONE;
    RETURN 'written';
}";

/// The first step of a delete, and the fence of a subject: make the task `$id`
/// a tombstone, in a statement that touches nothing but its record, so it is
/// quick enough to land between a run's writes to that record (its checkpoints
/// and batches). Afterwards every fenced write is refused, and no judge created
/// from then on gets a copy of it. A Judge's request hash is keyed, so it
/// stays.
///
/// Returns whether it changed the task, which a tombstone isn't; `NONE` when
/// the task isn't stored.
const ENTOMB_TASK: &str = "{
    LET $was = type::record('tasks', $id).state;
    IF $was = NONE { RETURN NONE };
    IF $was = 'deleted' { RETURN false };
    UPDATE type::record('tasks', $id) SET
        state = 'deleted',
        request_hash = IF kind = 'judge' THEN request_hash ELSE NONE END,
        metadata_json = NONE, error = NONE, threshold_version = NONE, claim = NONE,
        claimed_by = NONE, lease_until = NONE, pin = NONE, deadline_at = NONE,
        place = 'any', queued_at = NONE, progressed = false, run_on = NONE,
        finished_at = NONE, updated_at = $ts
        RETURN NONE;
    RETURN true;
};";

/// What is left of the data of the tombstone `$id`: an [`EntombedRow`]. Read
/// after [`ENTOMB_TASK`], so no run adds to it any more.
const ENTOMBED_DATA: &str = "
    RETURN {
        spec_json: type::record('task_inputs', $id).spec_json,
        hashes: array::distinct(
            (SELECT VALUE content_hash FROM results WHERE task_id = $id)
                .filter(|$h| $h != NONE AND $h != NULL)),
        texts: (SELECT VALUE output_json FROM results
            WHERE task_id = $id AND string::starts_with(output_json ?? '', '{\"Text\":')),
        left: type::record('task_inputs', $id).id != NONE
            OR type::record('outbox', $id).id != NONE
            OR type::record('judgements', $id).id != NONE
            OR array::len((SELECT VALUE id FROM results WHERE task_id = $id LIMIT 1)) > 0
            OR array::len((SELECT VALUE id FROM samples WHERE task_id = $id LIMIT 1)) > 0
            OR array::len((SELECT VALUE id FROM task_refs WHERE task_id = $id LIMIT 1)) > 0
            OR array::len((SELECT VALUE id FROM task_refs
                WHERE source_id = $id AND copy_json != NONE LIMIT 1)) > 0
    };
";

/// The second step: remove a tombstone's records (SurrealDB does not
/// cascade), the copies judges have of it, and the cache entries of its
/// content and texts (`$hashes`, from what the first step read), in one
/// transaction. No run writes the records it removes any more, so it conflicts
/// with little: with the finish of a judge that counts one of the copies.
/// Returns a [`DataRemovedRow`].
const REMOVE_TASK_DATA: &str = "
    BEGIN TRANSACTION;
    LET $gone = type::record('tasks', $id).state = 'deleted';
    LET $records = IF $gone {
        array::len((SELECT VALUE id FROM results WHERE task_id = $id))
            + array::len((SELECT VALUE id FROM samples WHERE task_id = $id))
            + (IF type::record('task_inputs', $id).id != NONE { 1 } ELSE { 0 })
            + (IF type::record('outbox', $id).id != NONE { 1 } ELSE { 0 })
            + (IF type::record('judgements', $id).id != NONE { 1 } ELSE { 0 })
            + array::len((SELECT VALUE id FROM task_refs WHERE task_id = $id))
            + array::len((SELECT VALUE id FROM task_refs
                WHERE source_id = $id AND copy_json != NONE))
    } ELSE { 0 };
    LET $cached = IF array::len($hashes) = 0 { [] } ELSE {
        array::concat(
            (SELECT VALUE id FROM cache WHERE content_hash IN $hashes),
            (SELECT VALUE id FROM url_cache WHERE content_hash IN $hashes)
        )
    };
    IF $gone {
        DELETE samples WHERE task_id = $id RETURN NONE;
        DELETE results WHERE task_id = $id RETURN NONE;
        DELETE type::record('task_inputs', $id) RETURN NONE;
        DELETE type::record('outbox', $id) RETURN NONE;
        DELETE type::record('judgements', $id) RETURN NONE;
        DELETE task_refs WHERE task_id = $id RETURN NONE;
        UPDATE task_refs SET copy_json = NONE
            WHERE source_id = $id AND copy_json != NONE
            RETURN NONE;
    };
    FOR $entry IN $cached { DELETE $entry RETURN NONE; };
    RETURN { records: $records, cached: array::len($cached) };
    COMMIT TRANSACTION;
";

/// The finished tasks and tombstones last updated before `$cutoff`, at most
/// `$limit`.
const PURGE_CANDIDATES: &str = "
    SELECT VALUE key FROM tasks
    WHERE state IN ['completed', 'failed', 'cancelled', 'deleted'] AND updated_at < $cutoff
    LIMIT $limit
";

/// Removes the records of the tasks `$ids`, then the tasks themselves,
/// checked again: a task deleted meanwhile is a fresh tombstone, which stays
/// (with nothing left to lose). Children go first, so a purge that stops
/// part-way leaves a task to purge next time, never an orphaned record. A
/// judgement goes in the one statement that removes its task, so no read finds
/// a completed judge without one. The copies judges have of a purged task
/// stay. Statement [`PURGED_KEYS`] returns the keys of the tasks removed.
const PURGE_TASKS: &str = "
    DELETE samples WHERE task_id IN $ids RETURN NONE;
    DELETE results WHERE task_id IN $ids RETURN NONE;
    DELETE $ids.map(|$id| type::record('task_inputs', $id)) RETURN NONE;
    DELETE $ids.map(|$id| type::record('outbox', $id)) RETURN NONE;
    DELETE task_refs WHERE task_id IN $ids RETURN NONE;
    {
        DELETE $ids.map(|$id| type::record('judgements', $id)) RETURN NONE;
        RETURN DELETE $ids.map(|$id| type::record('tasks', $id))
            WHERE state IN ['completed', 'failed', 'cancelled', 'deleted'] AND updated_at < $cutoff
            RETURN VALUE $before.key;
    };
";

/// The statement of [`PURGE_TASKS`] that removes the tasks.
const PURGED_KEYS: usize = 5;

/// Tasks removed per purge round.
const PURGE_BATCH: usize = 500;

/// Tries of a create that keeps conflicting with other writes.
const CREATE_TRIES: u64 = 6;

#[async_trait]
impl TaskStore for SurrealStorage {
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
        let row: Option<TaskRow> = self
            .db
            .query(format!(
                "SELECT {} FROM ONLY type::record('tasks', $id)",
                TaskRow::FIELDS
            ))
            .bind(("id", id.to_string()))
            .await?
            .take_row(0)?;
        row.map(Task::try_from).transpose()
    }

    async fn task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<RequestMatch>> {
        // Each form reads its unique index.
        let condition = match owner {
            Some(_) => "owner = $owner AND request_id = $request_id",
            None => "anonymous_request = $request_id",
        };
        let row: Option<RequestRow> = self
            .db
            .query(format!(
                "SELECT {} FROM ONLY tasks WHERE {condition} LIMIT 1",
                RequestRow::FIELDS
            ))
            .bind(("owner", owner.map(str::to_string)))
            .bind(("request_id", request_id.to_string()))
            .await?
            .take(0)?;
        row.map(RequestMatch::try_from).transpose()
    }

    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
        let mut conditions = Vec::new();
        if query.owner.is_some() {
            conditions.push("owner = $owner");
        }
        if query.states.is_empty() {
            // Tombstones only when asked for by name.
            conditions.push("state != 'deleted'");
        } else {
            conditions.push("state IN $states");
        }
        if query.created_after.is_some() {
            conditions.push("created_at >= $after_ts");
        }
        if query.created_before.is_some() {
            conditions.push("created_at < $before_ts");
        }
        if query.after.is_some() {
            conditions.push("(created_at < $cur_ts OR (created_at = $cur_ts AND key < $cur_id))");
        }
        let limit = query.limit.max(1);
        // One extra row tells whether another page follows.
        let sql = format!(
            "SELECT {} FROM tasks WHERE {} ORDER BY created_at DESC, key DESC LIMIT {}",
            TaskRow::FIELDS,
            conditions.join(" AND "),
            limit + 1
        );
        let states: Vec<String> = query
            .states
            .iter()
            .map(|s| s.as_str().to_string())
            .collect();
        let (cur_ts, cur_id) = query
            .after
            .as_ref()
            .map_or((0, String::new()), |c| (c.created_at, c.id.clone()));
        let rows: Vec<TaskRow> = self
            .db
            .query(sql)
            .bind(("owner", query.owner.clone().flatten()))
            .bind(("states", states))
            .bind(("after_ts", query.created_after.unwrap_or(0)))
            .bind(("before_ts", query.created_before.unwrap_or(0)))
            .bind(("cur_ts", cur_ts))
            .bind(("cur_id", cur_id))
            .await?
            .take(0)?;
        let more = rows.len() > limit;
        let tasks = rows
            .into_iter()
            .take(limit)
            .map(Task::try_from)
            .collect::<Result<Vec<_>>>()?;
        let next = tasks.last().filter(|_| more).map(|task| TaskCursor {
            created_at: task.created_at,
            id: task.id.clone(),
        });
        Ok(TaskPage { tasks, next })
    }

    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>> {
        let rows: Vec<StateCountRow> = self
            .db
            .query("SELECT state, count() AS n FROM tasks GROUP BY state")
            .await?
            .take(0)?;
        rows.into_iter()
            .map(|row| Ok((row.state.parse::<TaskState>()?, row.n.stored()?)))
            .collect()
    }

    async fn set_task_state(&self, id: &str, state: TaskState, fence: Fence<'_>) -> Result<bool> {
        if state.is_terminal() {
            return Err(StorageError::terminal_state(state));
        }
        let written = retry_conflicts(|| async {
            self.db
                .query(
                    "UPDATE type::record('tasks', $id) SET state = $state, updated_at = $ts
                     WHERE state IN ['queued', 'processing'] AND ($fence = NONE OR claim = $fence)
                     RETURN VALUE state",
                )
                .bind(("id", id.to_string()))
                .bind(("state", state.as_str().to_string()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .bind(("fence", fence.token().map(str::to_string)))
                .await?
                .take::<Vec<String>>(0)
        })
        .await?;
        Ok(!written.is_empty())
    }

    async fn request_cancel(&self, id: &str) -> Result<CancelAsked> {
        let marked = retry_conflicts(|| async {
            self.db
                .query(REQUEST_CANCEL)
                .bind(("id", id.to_string()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?
                .take::<Option<Value>>(0)
        })
        .await?;
        let Some(row) = marked else {
            return Ok(CancelAsked::Over);
        };
        let state = decode::<StateRow>(row.clone())?.state;
        CancelAsked::from_stored(&state, || decode::<FoundWaitingRow>(row)?.try_into())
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
        // A conflict means another write to the task (a finish, a claim, a
        // cancel) or to its refs committed first: the rerun reads what it left.
        let finished = retry_conflicts(|| async {
            self.db
                .query(FINISH_TASK)
                .bind(("id", id.to_string()))
                .bind(("state", state.as_str().to_string()))
                .bind(("error", error.clone()))
                .bind(("threshold_version", threshold_version))
                .bind(("fence", fence.token().map(str::to_string)))
                .bind(("target", target.map(str::to_string)))
                .bind(("holder", holder.map(str::to_string)))
                .bind(("ttl", ttl))
                .bind(("delivered", delivered))
                .bind(("ts", ts))
                .bind(("judgement", judgement.clone()))
                .bind(("copies", finish.copies.map(i64::from)))
                .bind(("unless_cancelled", finish.unless_cancelled))
                .bind(("if_lapsed", finish.if_lapsed))
                .await?
                .take::<Option<String>>(0)
        })
        .await?;
        match finished.as_deref() {
            Some("written") => Ok(Finished::Written),
            Some("not_held") => Ok(Finished::NotHeld),
            Some("cancel_requested") => Ok(Finished::CancelRequested),
            Some("copy_gone") => Ok(Finished::CopyGone),
            other => Err(StorageError::Corrupt(format!(
                "the finish of task '{id}' returned {other:?}"
            ))),
        }
    }

    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>> {
        let (entombed, data) = retry_conflicts(|| async {
            let mut resp = self
                .db
                .query(ENTOMB_TASK)
                .query(ENTOMBED_DATA)
                .bind(("id", id.to_string()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?
                .check()?;
            Ok((
                resp.take::<Option<bool>>(0)?,
                resp.take::<Option<EntombedRow>>(1)?,
            ))
        })
        .await?;
        let Some(entombed) = entombed else {
            return Ok(None);
        };
        let data = data.ok_or_else(|| {
            StorageError::Corrupt(format!("the data left of task '{id}' is missing"))
        })?;
        if !entombed && !data.left {
            return Ok(Some(DeletedTask::default()));
        }
        let hashes: BTreeSet<String> = data
            .texts
            .iter()
            .flat_map(|json| TextOutput::stored_content_hashes(json))
            .chain(
                // `clear_results` may have removed the results that named them.
                data.spec_json
                    .iter()
                    .flat_map(|json| TaskSpec::stored_content_hashes(id, json)),
            )
            .chain(data.hashes)
            .collect();
        let hashes: Vec<String> = hashes.into_iter().collect();
        let removed = retry_conflicts(|| async {
            let mut resp = self
                .db
                .query(REMOVE_TASK_DATA)
                .bind(("id", id.to_string()))
                .bind(("hashes", hashes.clone()))
                .await?;
            if let Some(e) = transaction_error(resp.take_errors()) {
                return Err(e);
            }
            // The `RETURN`, before `COMMIT`.
            let last = resp.num_statements().saturating_sub(2);
            resp.take::<Option<DataRemovedRow>>(last)
        })
        .await?
        .ok_or_else(|| {
            StorageError::Corrupt(format!("the delete of task '{id}' returned nothing"))
        })?;
        Ok(Some(DeletedTask {
            deleted_now: entombed || removed.records > 0,
            uploads: data
                .spec_json
                .as_deref()
                .and_then(Input::stored_upload_path)
                .into_iter()
                .collect(),
            cache_entries: removed.cached.stored()?,
        }))
    }

    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        let mut purged = 0;
        loop {
            let (found, removed) = self.purge_batch(cutoff_unix_secs).await?;
            purged += removed;
            if found < PURGE_BATCH || removed == 0 {
                return Ok(purged);
            }
        }
    }
}

impl SurrealStorage {
    /// Stores a new task, its input and its refs in one transaction.
    async fn insert_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, start: &TaskStart,
    ) -> Result<()> {
        let ts = SystemTime::now().unix_secs();
        let metadata = task.metadata_json()?;
        let error = task.error.as_ref().map(TaskError::to_json).transpose()?;
        let threshold_version = task.threshold_version_column()?;
        let spec = input.spec_json()?;
        let passthrough = input.passthrough_json()?;
        let refs: Vec<TaskRefRow> = judge
            .map_or(&[][..], |j| &j.refs)
            .iter()
            .map(TaskRefRow::try_from)
            .collect::<Result<_>>()?;
        // Tells this call's record from another writer's when its answer
        // is lost.
        let nonce = create_nonce();
        let mut tries = 0;
        loop {
            let created = self
                .db
                .query(CREATE_TASK)
                .bind(("nonce", nonce.clone()))
                .bind(("id", task.id.clone()))
                .bind(("kind", task.kind.as_str().to_string()))
                .bind(("owner", task.owner.clone()))
                .bind(("request_id", task.request_id.clone()))
                .bind(("request_hash", task.request_hash.clone()))
                .bind(("state", start.state.as_str().to_string()))
                .bind(("revision", task.revision.clone()))
                .bind(("profile", task.profile.as_str().to_string()))
                .bind(("metadata", metadata.clone()))
                .bind(("attempts", i64::from(start.attempts)))
                .bind(("error", error.clone()))
                .bind(("threshold_version", threshold_version))
                .bind(("claim", start.claim.clone()))
                .bind(("holder", start.holder.clone()))
                .bind(("lease_for", start.lease_for))
                .bind(("started", start.started))
                .bind(("pin", start.pin.clone()))
                .bind(("ts", ts))
                .bind(("finished", start.state.is_terminal().then_some(ts)))
                .bind(("spec", spec.clone()))
                .bind(("passthrough", passthrough.clone()))
                .bind((
                    "judge",
                    task.judge.as_ref().map(|name| name.as_str().to_string()),
                ))
                .bind(("class", task.class.as_str().to_string()))
                .bind(("place", start.place.clone()))
                .bind((
                    "subject_key_hash",
                    judge.map(|j| j.subject_key_hash.as_str().to_string()),
                ))
                .bind(("secret_id", judge.map(|j| j.secret_id.as_str().to_string())))
                .bind(("run_on", start.run_on.clone()))
                .bind(("deadline", start.deadline))
                .bind(("refs", refs.clone()))
                .await;
            let e = match created {
                Ok(mut resp) => match transaction_error(resp.take_errors()) {
                    Some(e) => e,
                    None => return Ok(()),
                },
                Err(e) => e,
            };
            // Another writer may have stored this id or request id first:
            // reported as "already exists" or "already contains", or, when
            // the two writes overlapped, as a failed commit. Or this write
            // landed and its answer was lost. A look that fails too says
            // nothing: the first error stands.
            let Ok(stored) = self.stored_nonce(&task.id).await else {
                return Err(e.into());
            };
            match stored {
                Some(CreateNonceRow { create_nonce })
                    if create_nonce.as_deref() == Some(&nonce) =>
                {
                    return Ok(());
                }
                Some(_) => return Err(StorageError::TaskExists(task.id.clone())),
                None if takes_a_request_id(&e) => {
                    return Err(StorageError::RequestExists(
                        task.request_id.clone().unwrap_or_default(),
                    ));
                }
                None if !e.is_conflict() => return Err(e.into()),
                None => {}
            }
            tries += 1;
            if tries == CREATE_TRIES {
                return Err(StorageError::Contended(e.to_string()));
            }
            tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
        }
    }

    /// Makes the task a tombstone; `false` if it is one already or isn't
    /// stored.
    pub(super) async fn entomb(&self, id: &str) -> Result<bool> {
        let entombed = retry_conflicts(|| async {
            self.db
                .query(ENTOMB_TASK)
                .bind(("id", id.to_string()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?
                .take::<Option<bool>>(0)
        })
        .await?;
        Ok(entombed == Some(true))
    }

    /// Purges at most [`PURGE_BATCH`] tasks: how many were found, and how many
    /// removed.
    async fn purge_batch(&self, cutoff_unix_secs: i64) -> Result<(usize, u64)> {
        let ids: Vec<String> = self
            .db
            .query(PURGE_CANDIDATES)
            .bind(("cutoff", cutoff_unix_secs))
            .bind(("limit", PURGE_BATCH as i64))
            .await?
            .take(0)?;
        if ids.is_empty() {
            return Ok((0, 0));
        }
        let found = ids.len();
        let purged = retry_conflicts(|| async {
            self.db
                .query(PURGE_TASKS)
                .bind(("ids", ids.clone()))
                .bind(("cutoff", cutoff_unix_secs))
                .await?
                .check()?
                .take::<Vec<String>>(PURGED_KEYS)
        })
        .await?;
        Ok((found, purged.len() as u64))
    }

    /// The claim on a stored task; `None` if the task isn't stored.
    async fn stored_nonce(&self, id: &str) -> Result<Option<CreateNonceRow>> {
        Ok(self
            .db
            .query("SELECT create_nonce FROM ONLY type::record('tasks', $id)")
            .bind(("id", id.to_string()))
            .await?
            .take(0)?)
    }
}

/// A value no other create shares: this process, the time and a count.
fn create_nonce() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now().unix_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Whether a create was refused because its request id is taken: one of the
/// unique indexes of `schema.rs` already holds it.
fn takes_a_request_id(error: &surrealdb::Error) -> bool {
    let message = error.to_string();
    message.contains("tasks_owner_request") || message.contains("tasks_anonymous_request")
}
