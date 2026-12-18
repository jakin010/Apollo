use std::time::{Duration, SystemTime};

use apollo_domain::{
    Input, Item, ItemState, ModelOutput, ModelResult, ModelState, SystemTimeExt, Task, TaskError,
    TaskState,
};

use super::SurrealStorage;
use super::conflict::{jitter_ms, retry_conflicts, transaction_error};
use super::dto::{
    DataRemovedRow, EntombedRow, ItemInsert, LoadedRow, ModelInsert, ModelRow, StateCountRow,
    StoredClaim, TaskKeyRow,
};
use super::item::triggered;
use crate::error::{Result, StorageError};
use crate::ext::{InputExt, StoredIntExt, SurrealErrorExt, TaskErrorExt};
use crate::legacy::ext::TaskExt;
use crate::{DeletedTask, Fence, Lease, TaskCursor, TaskPage, TaskQuery};

/// The first step of a delete: make the task a tombstone, touching nothing
/// but its row, so it is quick enough to land between a run's writes to that
/// row (its checkpoints). Afterwards every fenced write is refused. Says
/// whether the task was found, whether it was made a tombstone now, and what
/// the second step needs of its items (those left, for a tombstone whose
/// second step failed).
const ENTOMB_TASK: &str = "{
    LET $t = (SELECT VALUE state FROM ONLY type::record('task', $tid));
    LET $items = (SELECT input_json, content_hash FROM item WHERE task_id = $tid);
    IF $t != NONE AND $t != 'deleted' {
        UPDATE type::record('task', $tid) SET
            state = 'deleted', metadata_json = NONE, claim = NONE, claimed_by = NONE,
            lease_until = NONE, pin = NONE, finished_at = NONE, updated_at = $ts;
    };
    {
        found: $t != NONE,
        now: $t != NONE AND $t != 'deleted',
        inputs: $items.map(|$i| $i.input_json),
        hashes: array::distinct(
            $items.filter(|$i| $i.content_hash != NONE).map(|$i| $i.content_hash))
    }
}";

/// The second step: remove a tombstone's data (SurrealDB does not cascade, so
/// by hand), and the cache entries of its items' content (`$hashes`), in one
/// transaction. No run writes the rows it removes any more, so it conflicts
/// with little. Returns how many items and cache entries it removed.
const REMOVE_TASK_DATA: &str = "
    BEGIN TRANSACTION;
    LET $gone = (SELECT VALUE state FROM ONLY type::record('task', $tid)) = 'deleted';
    LET $items = IF $gone { (SELECT VALUE idx FROM item WHERE task_id = $tid) } ELSE { [] };
    LET $cached = IF array::len($hashes) = 0 { [] } ELSE {
        array::concat(
            (SELECT VALUE id FROM cache WHERE content_hash IN $hashes),
            (SELECT VALUE id FROM url_cache WHERE content_hash IN $hashes)
        )
    };
    IF $gone {
        DELETE frame WHERE task_id = $tid;
        DELETE model_result WHERE task_id = $tid;
        DELETE item WHERE task_id = $tid;
    };
    FOR $r IN $cached { DELETE $r; };
    RETURN { items: array::len($items), cached: array::len($cached) };
    COMMIT TRANSACTION;
";

/// A task with its items and their results, read in one statement, so it is
/// the task as it was at one moment.
pub(super) const LOAD_TASK: &str = "RETURN {
    task: (SELECT state, owner, metadata_json, request_id, created_at, updated_at, finished_at
        FROM ONLY type::record('task', $tid)),
    items: (SELECT idx, input_json, models_json, pipeline, state, error, retries, content_hash,
            stopped_by, pipeline_revision
        FROM item WHERE task_id = $tid ORDER BY idx),
    results: (SELECT item_idx, label, state, output_json, error, triggered_labels, low_quality,
            config_revision
        FROM model_result WHERE task_id = $tid)
}";

/// Persist a task, its items, and any pre-existing model results in one
/// transaction. `FOR` loops keep the bound parameter set fixed regardless of how
/// many items the task has.
const CREATE_TASK: &str = "
    BEGIN TRANSACTION;
    CREATE type::record('task', $tid) SET
        key = $tid, state = $tstate, attempts = 0, created_at = $ts, updated_at = $ts,
        owner = $owner, metadata_json = $metadata, request_id = $rid,
        claim = $claim, claimed_by = $holder, pin = $pin,
        lease_until = IF $claim = NONE THEN NONE ELSE time::now() + $ttl END;
    FOR $it IN $items {
        CREATE type::record('item', [$tid, $it.idx]) SET
            task_id = $tid, idx = $it.idx, input_json = $it.input_json,
            models_json = $it.models_json, pipeline = $it.pipeline, state = $it.state, error = $it.error,
            content_hash = $it.content_hash, webhook_delivered = false, retries = 0;
    };
    FOR $mr IN $mrs {
        CREATE type::record('model_result', [$tid, $mr.item_idx, $mr.label]) SET
            task_id = $tid, item_idx = $mr.item_idx, label = $mr.label,
            state = $mr.state, output_json = $mr.output_json, error = $mr.error,
            triggered_labels = $mr.triggered_labels, low_quality = $mr.low_quality,
            config_revision = $mr.config_revision, steps_completed = 0;
    };
    COMMIT TRANSACTION;
";

/// Tasks removed per purge transaction.
const PURGE_BATCH: usize = 500;

/// Tasks read per round trip.
const LOAD_CHUNK: usize = 50;

impl SurrealStorage {
    pub(super) async fn load_task(&self, id: &str) -> Result<Option<Task>> {
        let tasks = self
            .load_tasks(std::slice::from_ref(&id.to_string()))
            .await?;
        Ok(tasks.into_iter().flatten().next())
    }

    /// The tasks of `ids`, in their order (`None` for one that isn't stored),
    /// a chunk of them per round trip. Each is read as it was at one moment.
    async fn load_tasks(&self, ids: &[String]) -> Result<Vec<Option<Task>>> {
        let mut tasks = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(LOAD_CHUNK) {
            let sql: String = (0..chunk.len())
                .map(|i| LOAD_TASK.replace("$tid", &format!("$tid{i}")) + ";")
                .collect();
            let mut query = self.db.query(sql);
            for (i, id) in chunk.iter().enumerate() {
                query = query.bind((format!("tid{i}"), id.clone()));
            }
            let mut resp = query.await?;
            for (i, id) in chunk.iter().enumerate() {
                let row: Option<LoadedRow> = resp.take(i)?;
                tasks.push(row.map(|r| Self::task_from(id, r)).transpose()?.flatten());
            }
        }
        Ok(tasks)
    }

    /// A task from its stored rows. Every requested model starts `Queued`;
    /// stored `model_result` rows overlay that baseline, so a model that hasn't
    /// started still reads back as queued. A tombstone reads as having no
    /// items, also while they are being removed (see
    /// [`Storage::delete_task`](crate::Storage::delete_task)).
    fn task_from(id: &str, row: LoadedRow) -> Result<Option<Task>> {
        let LoadedRow {
            task: Some(trow),
            items: mut irows,
            results: mrows,
        } = row
        else {
            return Ok(None);
        };
        let state = trow.state.parse::<TaskState>()?;
        let owner = trow.owner;
        let metadata = match trow.metadata_json {
            Some(j) => serde_json::from_str(&j)?,
            None => Default::default(),
        };

        if state == TaskState::Deleted {
            irows.clear();
        }
        let mut by_item = std::collections::HashMap::<i64, Vec<ModelRow>>::new();
        for mr in mrows {
            by_item.entry(mr.item_idx).or_default().push(mr);
        }

        let mut items = Vec::with_capacity(irows.len());
        for ir in irows {
            let input: Input = serde_json::from_str(&ir.input_json)?;
            let models: Vec<String> = serde_json::from_str(&ir.models_json)?;

            let mut results = std::collections::BTreeMap::new();
            for label in &models {
                results.insert(label.clone(), ModelResult::queued());
            }

            for mr in by_item.remove(&ir.idx).unwrap_or_default() {
                let output = match mr.output_json {
                    Some(j) => Some(serde_json::from_str::<ModelOutput>(&j)?),
                    None => None,
                };
                results.insert(
                    mr.label,
                    ModelResult {
                        state: mr.state.parse::<ModelState>()?,
                        output,
                        error: mr.error.map(TaskError::from_stored),
                        triggered_labels: mr
                            .triggered_labels
                            .unwrap_or_default()
                            .into_iter()
                            .map(|id| id as u32)
                            .collect(),
                        low_quality: mr.low_quality.unwrap_or(false),
                        config_revision: mr.config_revision,
                    },
                );
            }

            items.push(Item {
                input,
                models,
                pipeline: ir.pipeline,
                state: ir.state.parse::<ItemState>()?,
                results,
                error: ir.error.map(TaskError::from_stored),
                retries: ir.retries.stored()?,
                content_hash: ir.content_hash,
                stopped_by: ir.stopped_by,
                pipeline_revision: ir.pipeline_revision,
            });
        }

        Ok(Some(Task {
            id: id.to_string(),
            state,
            items,
            owner,
            metadata,
            request_id: trow.request_id,
            created_at: trow.created_at.unwrap_or(0),
            updated_at: trow.updated_at.unwrap_or(0),
            finished_at: trow.finished_at,
        }))
    }

    pub(super) async fn surreal_create_task(
        &self, task: &Task, lease: Option<&Lease<'_>>, pin: Option<&str>,
    ) -> Result<()> {
        let ts = SystemTime::now().unix_secs();
        let mut items = Vec::with_capacity(task.items.len());
        let mut mrs = Vec::new();
        for (idx, item) in task.items.iter().enumerate() {
            items.push(ItemInsert {
                idx: idx as i64,
                input_json: serde_json::to_string(&item.input)?,
                models_json: serde_json::to_string(&item.models)?,
                pipeline: item.pipeline.clone(),
                state: item.state.as_str().to_string(),
                error: item.error.as_ref().map(TaskError::to_json).transpose()?,
                content_hash: item.content_hash.clone(),
            });
            for (label, mr) in &item.results {
                mrs.push(ModelInsert {
                    item_idx: idx as i64,
                    label: label.clone(),
                    state: mr.state.as_str().to_string(),
                    output_json: match &mr.output {
                        Some(o) => Some(serde_json::to_string(o)?),
                        None => None,
                    },
                    error: mr.error.as_ref().map(TaskError::to_json).transpose()?,
                    triggered_labels: triggered(&mr.triggered_labels),
                    low_quality: mr.low_quality.then_some(true),
                    config_revision: mr.config_revision.clone(),
                });
            }
        }

        let metadata = task.metadata_json()?;
        let mut tries = 0;
        loop {
            let created = self
                .db
                .query(CREATE_TASK)
                .bind(("tid", task.id.clone()))
                .bind(("tstate", task.state.as_str().to_string()))
                .bind(("owner", task.owner.clone()))
                .bind(("metadata", metadata.clone()))
                .bind(("rid", task.request_id.clone()))
                .bind(("ts", ts))
                .bind(("items", items.clone()))
                .bind(("mrs", mrs.clone()))
                .bind(("claim", lease.map(|l| l.token.to_string())))
                .bind(("holder", lease.map(Lease::holder)))
                .bind(("ttl", lease.map_or(Duration::ZERO, |l| l.ttl)))
                .bind(("pin", pin.map(str::to_string)))
                .await;
            let e = match created {
                Ok(mut resp) => match transaction_error(resp.take_errors()) {
                    Some(e) => e,
                    None => return Ok(()),
                },
                Err(e) => e,
            };
            // Another writer may have stored this id first: reported as
            // "already exists", or, when the two writes overlapped, as a
            // failed commit. Or this write landed and its answer was lost.
            // A look that fails too says nothing: the first error stands.
            let Ok(stored) = self.stored_claim(&task.id).await else {
                return Err(e.into());
            };
            match stored {
                Some(StoredClaim { claim: Some(claim) })
                    if lease.is_some_and(|l| l.token == claim) =>
                {
                    return Ok(());
                }
                Some(_) => return Err(StorageError::TaskExists(task.id.clone())),
                None if !e.is_conflict() => return Err(e.into()),
                None => {}
            }
            // A conflict with some other write; try again, a little later
            // each time (writers racing in lockstep drift apart).
            tries += 1;
            if tries == 6 {
                return Err(StorageError::Contended(e.to_string()));
            }
            tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
        }
    }

    /// The claim on a stored task; `None` if the task isn't stored.
    async fn stored_claim(&self, id: &str) -> Result<Option<StoredClaim>> {
        let mut resp = self
            .db
            .query("SELECT claim FROM ONLY type::record('task', $tid)")
            .bind(("tid", id.to_string()))
            .await?;
        Ok(resp.take(0)?)
    }

    pub(super) async fn surreal_set_task_state(
        &self, id: &str, state: TaskState, fence: Fence<'_>,
    ) -> Result<bool> {
        // Conditional on the current state, like `cancel_task_if_active`, and
        // on the claim.
        let query = if state.is_terminal() {
            "UPDATE type::record('task', $tid) SET state = $state, updated_at = $ts, finished_at = $ts
             WHERE state IN ['queued', 'processing'] AND ($fence = NONE OR claim = $fence)
             RETURN VALUE state"
        } else {
            "UPDATE type::record('task', $tid) SET state = $state, updated_at = $ts
             WHERE state IN ['queued', 'processing'] AND ($fence = NONE OR claim = $fence)
             RETURN VALUE state"
        };
        let mut resp = self
            .db
            .query(query)
            .bind(("tid", id.to_string()))
            .bind(("state", state.as_str().to_string()))
            .bind(("ts", SystemTime::now().unix_secs()))
            .bind(("fence", fence.token().map(str::to_string)))
            .await?;
        let vals: Vec<String> = resp.take(0)?;
        Ok(!vals.is_empty())
    }

    pub(super) async fn surreal_cancel_task_if_active(&self, id: &str) -> Result<bool> {
        // Conditional on the current state, so a task that has just finished is
        // never overwritten; RETURN VALUE yields a row only when it matched.
        let mut resp = self
            .db
            .query(
                "UPDATE type::record('task', $tid)
                 SET state = $state, updated_at = $ts, finished_at = $ts
                 WHERE state IN ['queued', 'processing']
                 RETURN VALUE state",
            )
            .bind(("tid", id.to_string()))
            .bind(("state", TaskState::Cancelled.as_str().to_string()))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let vals: Vec<String> = resp.take(0)?;
        Ok(!vals.is_empty())
    }

    pub(super) async fn surreal_delete_task(&self, id: &str) -> Result<Option<DeletedTask>> {
        let entombed = retry_conflicts(|| async {
            let mut resp = self
                .db
                .query(ENTOMB_TASK)
                .bind(("tid", id.to_string()))
                .bind(("ts", SystemTime::now().unix_secs()))
                .await?;
            resp.take::<Option<EntombedRow>>(0)
        })
        .await?;
        let Some(task) = entombed.filter(|r| r.found) else {
            return Ok(None);
        };
        if !task.now && task.inputs.is_empty() {
            return Ok(Some(DeletedTask::default()));
        }
        // The content hashes as the first step read them: a retention purge
        // meanwhile may have removed the items that held them.
        let removed = retry_conflicts(|| async {
            let mut resp = self
                .db
                .query(REMOVE_TASK_DATA)
                .bind(("tid", id.to_string()))
                .bind(("hashes", task.hashes.clone()))
                .await?;
            if let Some(e) = transaction_error(resp.take_errors()) {
                return Err(e);
            }
            let last = resp.num_statements().saturating_sub(2);
            resp.take::<Option<DataRemovedRow>>(last)
        })
        .await?
        .ok_or_else(|| StorageError::Corrupt("a delete returned nothing".into()))?;
        Ok(Some(DeletedTask {
            deleted_now: task.now || removed.items > 0,
            uploads: task
                .inputs
                .iter()
                .filter_map(|input| Input::stored_upload_path(input))
                .collect(),
            cache_entries: removed.cached.max(0) as u64,
        }))
    }

    pub(super) async fn surreal_find_task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<String>> {
        let mut resp = self
            .db
            .query(
                "SELECT VALUE key FROM ONLY task WHERE request_id = $rid AND owner = $owner
                 ORDER BY created_at LIMIT 1",
            )
            .bind(("rid", request_id.to_string()))
            .bind(("owner", owner.map(str::to_string)))
            .await?;
        Ok(resp.take(0)?)
    }

    pub(super) async fn surreal_list_tasks(&self, query: &TaskQuery) -> Result<TaskPage> {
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
        let filter = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let limit = query.limit.max(1);
        // One extra row tells whether another page follows.
        let sql = format!(
            "SELECT key, created_at FROM task{filter}
             ORDER BY created_at DESC, key DESC LIMIT {}",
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
        let mut resp = self
            .db
            .query(sql)
            .bind(("owner", query.owner.clone().flatten()))
            .bind(("states", states))
            .bind(("after_ts", query.created_after.unwrap_or(0)))
            .bind(("before_ts", query.created_before.unwrap_or(0)))
            .bind(("cur_ts", cur_ts))
            .bind(("cur_id", cur_id))
            .await?;
        let rows: Vec<TaskKeyRow> = resp.take(0)?;
        let more = rows.len() > limit;
        let mut page = TaskPage::default();
        let mut last = None;
        let rows: Vec<TaskKeyRow> = rows.into_iter().take(limit).collect();
        let keys: Vec<String> = rows.iter().map(|r| r.key.clone()).collect();
        for task in self.load_tasks(&keys).await?.into_iter().flatten() {
            if query.lists(task.state) {
                page.tasks.push(task);
            }
        }
        if let Some(row) = rows.into_iter().last() {
            last = Some(TaskCursor {
                created_at: row.created_at,
                id: row.key,
            });
        }
        if more {
            page.next = last;
        }
        Ok(page)
    }

    pub(super) async fn surreal_count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>> {
        let mut resp = self
            .db
            .query("SELECT state, count() AS n FROM task GROUP BY state")
            .await?;
        let rows: Vec<StateCountRow> = resp.take(0)?;
        rows.into_iter()
            .map(|r| Ok((r.state.parse::<TaskState>()?, r.n.max(0) as u64)))
            .collect()
    }

    pub(super) async fn surreal_load_incomplete_tasks(&self) -> Result<Vec<Task>> {
        let mut resp = self
            .db
            .query(
                "SELECT VALUE key FROM task
                 WHERE state IN ['queued', 'processing'] ORDER BY created_at",
            )
            .await?;
        let ids: Vec<String> = resp.take(0)?;

        Ok(self.load_tasks(&ids).await?.into_iter().flatten().collect())
    }

    pub(super) async fn surreal_increment_attempts(&self, id: &str) -> Result<u32> {
        let mut resp = self
            .db
            .query(
                "UPDATE ONLY type::record('task', $tid) SET attempts += 1, updated_at = $ts
                 RETURN VALUE attempts",
            )
            .bind(("tid", id.to_string()))
            .bind(("ts", SystemTime::now().unix_secs()))
            .await?;
        let attempts: Option<i64> = resp.take(0)?;
        let attempts =
            attempts.ok_or_else(|| StorageError::Corrupt(format!("task '{id}' is not stored")))?;
        u32::try_from(attempts)
            .map_err(|_| StorageError::Corrupt(format!("task '{id}' has {attempts} attempts")))
    }

    pub(super) async fn surreal_purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64> {
        let mut purged = 0;
        loop {
            let (found, removed) = self.purge_finished_batch(cutoff_unix_secs).await?;
            purged += removed;
            if found < PURGE_BATCH || removed == 0 {
                return Ok(purged);
            }
        }
    }

    /// Purge at most [`PURGE_BATCH`] tasks: how many were found, and removed.
    async fn purge_finished_batch(&self, cutoff_unix_secs: i64) -> Result<(usize, u64)> {
        // SurrealDB does not cascade, so collect the doomed task ids first, then
        // delete children before the tasks themselves (a partial purge just leaves
        // a task to be retried next cycle — never an orphaned child).
        let mut resp = self
            .db
            .query(
                "SELECT VALUE key FROM task
                 WHERE state IN ['completed', 'failed', 'cancelled', 'deleted']
                   AND updated_at < $cutoff LIMIT $limit",
            )
            .bind(("cutoff", cutoff_unix_secs))
            .bind(("limit", PURGE_BATCH as i64))
            .await?;
        let ids: Vec<String> = resp.take(0)?;
        if ids.is_empty() {
            return Ok((0, 0));
        }
        let found = ids.len();

        // The tasks are checked again: one deleted meanwhile is a fresh
        // tombstone, which stays (with no children to lose).
        let mut resp = self
            .db
            .query(
                "DELETE frame WHERE task_id IN $ids;
                 DELETE model_result WHERE task_id IN $ids;
                 DELETE item WHERE task_id IN $ids;
                 DELETE task WHERE key IN $ids
                   AND state IN ['completed', 'failed', 'cancelled', 'deleted']
                   AND updated_at < $cutoff
                 RETURN VALUE $before.key;",
            )
            .bind(("ids", ids))
            .bind(("cutoff", cutoff_unix_secs))
            .await?
            .check()?;
        let purged: Vec<String> = resp.take(3)?;
        Ok((found, purged.len() as u64))
    }
}
