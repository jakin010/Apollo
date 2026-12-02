//! `apollo-storage` — persistence: the [`Storage`] trait + backends, plus resume
//! and retention helpers.
//!
//! The [`Storage`] trait is the seam new backends plug into. `[database].backend`
//! selects the implementation at startup via [`open`]. SQLite and SurrealDB are implemented; Postgres is a future seam.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;

use apollo_config::{Backend, DatabaseConfig};
use apollo_domain::{
    BlockedHash, BlocklistChange, ItemState, ListHeader, ModelOutput, ModelResult, Revocation,
    Sample, Task, TaskError, TaskState,
};

pub mod backends;
pub mod error;
pub mod lease;
pub mod resume;
pub mod retention;
#[cfg(feature = "test-util")]
pub mod testing;

pub use backends::{SqliteStorage, SurrealStorage};
pub use error::StorageError;
pub use lease::{ClaimMode, Claimable, Delivery, Fence, Held, Lease, Renewal};

/// Serialize a task error to the JSON stored in an `error` column.
fn error_to_json(error: Option<&TaskError>) -> Result<Option<String>, StorageError> {
    match error {
        Some(e) => Ok(Some(serde_json::to_string(e)?)),
        None => Ok(None),
    }
}

/// Parse a stored `error` column back into a task error, falling back to a
/// custom (uncategorized) error if the column is not valid JSON.
fn error_from_stored(raw: Option<String>) -> Option<TaskError> {
    raw.map(|s| serde_json::from_str::<TaskError>(&s).unwrap_or_else(|_| TaskError::custom(s)))
}

/// Current UNIX time in whole seconds, saturating to 0 before the epoch. Used for
/// the `created`/`updated` timestamps both backends stamp on writes.
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
pub use resume::PendingWebhook;

/// Which tasks [`Storage::list_tasks`] returns.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskQuery {
    /// `Some(owner)`: only that owner's tasks (`Some(None)` = tasks submitted
    /// without authentication). `None`: everyone's.
    pub owner: Option<Option<String>>,
    /// Only these states; all but deleted ones (tombstones) when empty.
    pub states: Vec<TaskState>,
    /// Created at or after / before these unix seconds.
    pub created_after: Option<i64>,
    pub created_before: Option<i64>,
    /// Page size (at least 1).
    pub limit: usize,
    /// Continue after this task (the last one of the previous page).
    pub after: Option<TaskCursor>,
}

impl TaskQuery {
    /// Whether a task read in `state` is listed: a tombstone only when asked
    /// for by name (a task may be deleted after its row matched the query).
    pub(crate) fn lists(&self, state: TaskState) -> bool {
        state != TaskState::Deleted || self.states.contains(&TaskState::Deleted)
    }
}

/// A position in the newest-first task order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCursor {
    pub created_at: i64,
    pub id: String,
}

/// The public key every instance sharing a database verifies tokens with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedKey {
    /// PASERK (`k4.public.…`).
    pub public_key: String,
    /// The node that stored it, if known.
    pub node: Option<String>,
}

/// What [`Storage::blocklist_apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListVersion {
    /// The list's version after the write: the one this write made, or the
    /// current one when it changed nothing.
    pub version: u64,
    /// The list's epoch, read in the write's transaction: which list (of
    /// those ever made under this name) the version belongs to.
    pub epoch: String,
    /// Entries the write changed (added, changed or removed); 0 when every
    /// entry already was as asked, and the version was left alone. A write
    /// run again (say, after its answer was lost) reads 0 here too, though
    /// the first run made a version: `changed: 0` says the list now holds
    /// what was asked, not that it did before.
    pub changed: u64,
}

/// The entries of a [`Storage::blocklist_apply`], checked: hashes normalized
/// (lowercase), and each hash at most once across adds and removes, so the
/// outcome doesn't depend on their order.
pub(crate) fn blocklist_write(
    adds: &[BlockedHash],
    removes: &[String],
) -> Result<(Vec<BlockedHash>, Vec<String>), StorageError> {
    // Errors name an entry by its place in the write, never by its hash
    // (hashes stay out of logs).
    let mut seen = std::collections::HashSet::new();
    let mut check = |hash: &str, at: &dyn Fn() -> String| {
        let hash = apollo_domain::blocklist::normalize_hash(hash)
            .ok_or_else(|| StorageError::Invalid(format!("{} is not a PDQ hash", at())))?;
        if seen.insert(hash.clone()) {
            Ok(hash)
        } else {
            Err(StorageError::Invalid(format!(
                "{} repeats a hash listed before it",
                at()
            )))
        }
    };
    let adds = adds
        .iter()
        .enumerate()
        .map(|(i, a)| {
            Ok(BlockedHash {
                hash: check(&a.hash, &|| format!("adds[{i}]"))?,
                ..a.clone()
            })
        })
        .collect::<Result<Vec<_>, StorageError>>()?;
    let removes = removes
        .iter()
        .enumerate()
        .map(|(i, h)| check(h, &|| format!("removes[{i}]")))
        .collect::<Result<Vec<_>, StorageError>>()?;
    Ok((adds, removes))
}

/// A [`Storage::blocklist_changes`] cursor and limit as stored values: the
/// hash lowercased like the keys, the limit bounded. `None` for a version
/// past any that can be stored (an `i64`): nothing comes after it.
pub(crate) fn blocklist_cursor(after: (u64, &str), limit: usize) -> Option<(i64, String, i64)> {
    let version = i64::try_from(after.0).ok()?;
    Some((version, after.1.to_ascii_lowercase(), stored_limit(limit)))
}

/// A [`Storage::blocklist_page`] cursor and limit as stored values (see
/// [`blocklist_cursor`]).
pub(crate) fn blocklist_page_cursor(after_hash: Option<&str>, limit: usize) -> (String, i64) {
    (
        after_hash.unwrap_or("").to_ascii_lowercase(),
        stored_limit(limit),
    )
}

/// `limit` as a query's `LIMIT`: at least 1, at most `u32::MAX` (the most
/// SurrealDB takes).
fn stored_limit(limit: usize) -> i64 {
    i64::from(u32::try_from(limit.max(1)).unwrap_or(u32::MAX))
}

/// What [`Storage::delete_task`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeletedTask {
    /// Whether this call deleted anything: `false` when the task was deleted
    /// already (a tombstone is left as it is).
    pub deleted_now: bool,
    /// The files its items read as uploads (the paths of
    /// [`Input::Bytes`](apollo_domain::Input::Bytes) inputs), for the caller
    /// to remove where they are local.
    pub uploads: Vec<std::path::PathBuf>,
    /// Result-cache entries removed: content entries and URL hints.
    pub cache_entries: u64,
}

/// The upload file an item's stored input (`input_json`) reads, if any. An
/// input that doesn't parse reads none.
pub(crate) fn upload_path(input_json: &str) -> Option<std::path::PathBuf> {
    match serde_json::from_str::<apollo_domain::Input>(input_json).ok()? {
        apollo_domain::Input::Bytes { path, .. } => Some(path),
        _ => None,
    }
}

/// One page of [`Storage::list_tasks`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskPage {
    pub tasks: Vec<Task>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<TaskCursor>,
}

/// Whether a task in `state` is finished (it gets a `finished_at`). A
/// deleted task is never written by [`Storage::set_task_state`]; it counts as
/// finished all the same.
pub(crate) fn is_terminal(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Deleted
    )
}

/// Whether an item in `state` is finished (its finished webhook is due).
pub(crate) fn item_terminal(state: ItemState) -> bool {
    matches!(
        state,
        ItemState::Completed | ItemState::Failed | ItemState::Cancelled
    )
}

/// The stored form of a task's metadata (`None` when empty).
pub(crate) fn metadata_to_json(
    metadata: &std::collections::BTreeMap<String, String>,
) -> Result<Option<String>, StorageError> {
    if metadata.is_empty() {
        Ok(None)
    } else {
        Ok(Some(serde_json::to_string(metadata)?))
    }
}

/// Persistence operations the rest of the app depends on. Task lifecycle is fully
/// persisted (it survives restarts), tracked at per-(item, model) granularity so
/// interrupted work can resume without redoing completed pieces.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait Storage: Send + Sync {
    /// Apply pending schema migrations. Idempotent.
    async fn migrate(&self) -> Result<(), StorageError>;

    // ----------------------------- lifecycle -----------------------------

    /// Persist a freshly submitted task (and its items, with any content hash
    /// they already carry) in one transaction, claimed by `lease` when given,
    /// and pinned to `pin` (the node its input is local to) when given. Fails with [`StorageError::TaskExists`],
    /// writing nothing, when a task with its id is already stored.
    async fn create_task(
        &self,
        task: &Task,
        lease: Option<&Lease<'_>>,
        pin: Option<&str>,
    ) -> Result<(), StorageError>;

    /// Load a full task, reconstructing per-model results. Backs `GetTask`.
    async fn get_task(&self, id: &str) -> Result<Option<Task>, StorageError>;

    /// Set the state of a task that is still `Queued` or `Processing`, and
    /// still claimed as `fence` says. A finished task keeps its state, so the
    /// first finish wins over any later write (from a stale runner, or another
    /// instance sharing the database). Returns whether the state was written.
    async fn set_task_state(
        &self,
        id: &str,
        state: TaskState,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Mark a task `Cancelled` only if it is still `Queued` or `Processing`, in
    /// one conditional write, so a cancel can never overwrite a task that has
    /// just finished. Returns whether the state changed.
    async fn cancel_task_if_active(&self, id: &str) -> Result<bool, StorageError>;

    /// Set the state (and error) of an item that hasn't finished, while its
    /// task is claimed as `fence` says. A completed, failed or cancelled item
    /// keeps its state. A write that finishes the item also records its
    /// finished webhook as `delivery` says. Returns whether it was written.
    async fn set_item_state(
        &self,
        task_id: &str,
        item: usize,
        state: ItemState,
        error: Option<&TaskError>,
        fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool, StorageError>;

    /// Fail an item that hasn't finished with `error`, and each of `models`
    /// with it, in one transaction, while its task is claimed as `fence` says,
    /// recording its finished webhook as `delivery` says. Nothing is written
    /// otherwise. Returns whether it was written.
    async fn set_item_failed(
        &self,
        task_id: &str,
        item: usize,
        error: &TaskError,
        models: &[String],
        fence: Fence<'_>,
        delivery: Delivery<'_>,
    ) -> Result<bool, StorageError>;

    /// The id of the task `owner` created with idempotency key `request_id`, if
    /// any (`owner` is `None` for tasks submitted without authentication).
    async fn find_task_by_request(
        &self,
        owner: Option<&str>,
        request_id: &str,
    ) -> Result<Option<String>, StorageError>;

    /// A page of tasks matching `query`, newest first (by creation time, then
    /// id). Backs `ListTasks`. Deleted tasks (tombstones) are listed only
    /// when `query.states` names [`TaskState::Deleted`].
    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, StorageError>;

    /// Insert or update the result for one (item, model), while its task is
    /// claimed as `fence` says. Leaves frame progress and the steps-completed
    /// marker untouched. Returns whether it was written.
    async fn upsert_model_result(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
        result: &ModelResult,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Delete task `id`'s data: its items, their results and samples (with
    /// any finished webhook still pending), and the result-cache entries
    /// keyed by its items' content hashes, with the URL hints pointing at
    /// them. The task row stays as a tombstone: state
    /// [`TaskState::Deleted`], keeping its id, owner, request id and
    /// `created_at`; its metadata, claim, pin and `finished_at` cleared, and
    /// `updated_at` now (when it was deleted, which retention goes by). With
    /// its claim cleared, no runner's fenced write lands any more. `None`
    /// when there is no such task. Idempotent: a tombstone is left as it is
    /// (`deleted_now: false`).
    ///
    /// SQLite does it in one transaction. SurrealDB makes the tombstone
    /// first, in a small write that a run's frequent writes can't keep
    /// refusing, then removes the data in a second transaction; a tombstone
    /// reads as having no items from the first on. When the second fails
    /// (with [`StorageError::Contended`] when it kept conflicting), the task
    /// is a tombstone with data left: deleting it again removes the rest.
    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>, StorageError>;

    // ------------------------- scan checkpoint --------------------------

    /// Append (or replace) a batch of classified samples atomically, while
    /// the task is claimed as `fence` says. Written incrementally, the sample
    /// rows are the resume checkpoint for an interrupted scan. Returns whether
    /// it was written (an empty batch writes nothing, and says so).
    async fn append_samples(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
        samples: &[Sample],
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Samples already classified for a (item, model), ordered by index. Seeds
    /// the dedupe set on resume.
    async fn load_samples(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
    ) -> Result<Vec<Sample>, StorageError>;

    /// Record how many sampling steps have fully completed, while the task is
    /// claimed as `fence` says. Reserved for skipping finished steps on
    /// resume; the engine does not use it yet (resume relies on the frame rows
    /// alone). Returns whether it was written.
    async fn set_steps_completed(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
        steps: u32,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    async fn steps_completed(
        &self,
        task_id: &str,
        item: usize,
        label: &str,
    ) -> Result<u32, StorageError>;

    // ------------------------------- resume ------------------------------

    /// Number of tasks in each state (states with no tasks are omitted). Backs
    /// `apollo status`.
    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>, StorageError>;

    /// All tasks still in a non-terminal state, fully reconstructed (the
    /// upload sweep keeps their files).
    async fn load_incomplete_tasks(&self) -> Result<Vec<Task>, StorageError>;

    /// Bump and return the resume attempt count. [`Storage::claim_task`] bumps
    /// it itself; this is for tools and tests.
    async fn increment_attempts(&self, id: &str) -> Result<u32, StorageError>;

    // ------------------------------- leases ------------------------------

    /// Whether other processes may share this database (SurrealDB): then
    /// leases decide who runs what. SQLite is one process's file.
    fn shared(&self) -> bool;

    /// Tasks a claim in `mode` may take, oldest first (creation time, then
    /// id), after `after`: unfinished ones, and cancelled ones with unfinished
    /// items (to finish them, as cancelled). Leaves out the ids in `skip`, and
    /// (except in [`ClaimMode::Force`]) tasks pinned to a node other than
    /// `node` whose lease ended less than `grace` ago.
    async fn claimable_tasks(
        &self,
        mode: ClaimMode,
        node: &str,
        skip: &[String],
        grace: std::time::Duration,
        after: Option<&TaskCursor>,
        limit: usize,
    ) -> Result<Vec<Claimable>, StorageError>;

    /// Claim the task `id` with `lease`, if it is still claimable as for
    /// [`Storage::claimable_tasks`]. Bumps its resume attempts when the claim
    /// it replaces was never handed back (its holder stopped: a crash), not
    /// when it was released or never claimed. Returns the attempts after the
    /// claim, or `None` when it wasn't claimable any more.
    async fn claim_task(
        &self,
        id: &str,
        lease: &Lease<'_>,
        mode: ClaimMode,
        grace: std::time::Duration,
    ) -> Result<Option<u32>, StorageError>;

    /// Renew each held claim for `ttl`, whatever its task's state, and say for
    /// each (in order) whether it is still held. Doesn't count as a change to
    /// the task.
    async fn renew_claims(
        &self,
        held: &[Held],
        ttl: std::time::Duration,
    ) -> Result<Vec<Renewal>, StorageError>;

    /// Hand held claims back (a graceful stop): the tasks are claimable at
    /// once, and the next claim counts no attempt. Returns how many were
    /// still held.
    async fn release_claims(&self, held: &[Held]) -> Result<u64, StorageError>;

    // -------------------------- webhook delivery -------------------------

    /// Every finished item whose webhook has not been delivered, whoever is
    /// delivering it (for status and metrics).
    async fn items_pending_webhook(&self) -> Result<Vec<PendingWebhook>, StorageError>;

    /// Claim up to `limit` of the finished items whose webhook is pending, for
    /// `holder` to deliver, for `ttl` on the database's clock: those whose
    /// delivery claim `mode` may take, for receiver `target` (or any, with
    /// `None`; items stored for any receiver go to every one). Returns the
    /// items claimed.
    async fn claim_pending_webhooks(
        &self,
        holder: &str,
        target: Option<&str>,
        mode: ClaimMode,
        ttl: std::time::Duration,
        limit: usize,
    ) -> Result<Vec<PendingWebhook>, StorageError>;

    /// Renew `holder`'s delivery claims on `items` for `ttl`, saying for each
    /// (in order) whether `holder` still holds it.
    async fn renew_webhook_claims(
        &self,
        holder: &str,
        items: &[PendingWebhook],
        ttl: std::time::Duration,
    ) -> Result<Vec<bool>, StorageError>;

    /// Hand back `holder`'s delivery claim on an item (its delivery failed),
    /// so any instance may deliver it. Returns whether `holder` held it.
    async fn release_webhook_claim(
        &self,
        task_id: &str,
        item: usize,
        holder: &str,
    ) -> Result<bool, StorageError>;

    /// Mark an item's webhook delivered, only while `holder` holds its delivery
    /// claim. Returns whether it did.
    async fn mark_webhook_delivered(
        &self,
        task_id: &str,
        item: usize,
        holder: &str,
    ) -> Result<bool, StorageError>;

    /// Persist an item's retry count (compared against `[app].max_retries`),
    /// while its task is claimed as `fence` says. Returns whether it was
    /// written.
    async fn set_item_retries(
        &self,
        task_id: &str,
        item: usize,
        retries: u32,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Record the BLAKE3 hash of the item's input (see
    /// [`Item::content_hash`](apollo_domain::Item::content_hash)), while its
    /// task is claimed as `fence` says. Returns whether it was written.
    async fn set_item_content_hash(
        &self,
        task_id: &str,
        item: usize,
        content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Record the model whose pipeline gate fired on the item (see
    /// [`Item::stopped_by`](apollo_domain::Item::stopped_by)), or clear it
    /// (`None`), while its task is claimed as `fence` says. Returns whether
    /// it was written.
    async fn set_item_stopped_by(
        &self,
        task_id: &str,
        item: usize,
        model: Option<&str>,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Record the revision of the pipeline definition a run of the item uses
    /// (see [`Item::pipeline_revision`](apollo_domain::Item::pipeline_revision)),
    /// while its task is claimed as `fence` says. Returns whether it was
    /// written.
    async fn set_item_pipeline_revision(
        &self,
        task_id: &str,
        item: usize,
        revision: &str,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    // ------------------------------ retention ----------------------------

    /// Delete finished tasks, and tombstones of deleted ones, last updated
    /// before `cutoff` (unix seconds). Returns the number of tasks removed.
    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64, StorageError>;

    // -------------------------------- cache ------------------------------
    //
    // Entries are keyed by content (or URL) hash, model label and `revision`:
    // the model's result-cache key, its output fingerprint
    // (`apollo_inference::output_fingerprint`). The column keeps its old name.

    /// Look up a cached model output by content hash. `fresh_after` is a lower
    /// bound on `created_at` in unix seconds (`0` = no TTL). Returns the output if
    /// a fresh entry exists.
    async fn cache_lookup(
        &self,
        content_hash: &str,
        model: &str,
        revision: &str,
        fresh_after: i64,
    ) -> Result<Option<ModelOutput>, StorageError>;

    /// Store a model output under its content hash (upsert; refreshes
    /// `created_at`), while the task it was computed for is claimed as `fence`
    /// says: a run whose task was deleted doesn't cache its content again.
    /// Returns whether it was written.
    async fn cache_store(
        &self,
        task_id: &str,
        content_hash: &str,
        model: &str,
        revision: &str,
        output: &ModelOutput,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Look up the content hash a URL last resolved to (the url->content hint).
    /// `fresh_after` as above.
    async fn url_cache_lookup(
        &self,
        url_hash: &str,
        model: &str,
        revision: &str,
        fresh_after: i64,
    ) -> Result<Option<String>, StorageError>;

    /// Record the content hash a URL resolved to (upsert; refreshes
    /// `created_at`), fenced as [`Storage::cache_store`] is. Returns whether
    /// it was written.
    async fn url_cache_store(
        &self,
        task_id: &str,
        url_hash: &str,
        model: &str,
        revision: &str,
        content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError>;

    /// Delete content-cache and url-cache entries created before `cutoff` (unix
    /// seconds). Returns the number of entries removed.
    async fn purge_cache_before(&self, cutoff_unix_secs: i64) -> Result<u64, StorageError>;

    // -------------------------------- auth -------------------------------
    //
    // On a database instances share, the public key they all verify tokens
    // with (its private key stays on the host that made it), and the token
    // revocations they all apply.

    /// The stored public key, if any.
    async fn auth_key(&self) -> Result<Option<SharedKey>, StorageError>;

    /// Store `public_key` (from `node`) unless a key is stored already; never
    /// overwrites. Returns the key stored afterwards, this call's or the
    /// earlier one: callers racing on an empty database all get the same one.
    async fn publish_auth_key(
        &self,
        public_key: &str,
        node: &str,
    ) -> Result<SharedKey, StorageError>;

    /// Store `public_key` (from `node`), replacing any stored key: a rotation.
    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<(), StorageError>;

    /// Record a revocation (again: refreshes when it was revoked).
    async fn add_revocation(&self, revocation: &Revocation) -> Result<(), StorageError>;

    /// Remove a revocation. Returns whether it was stored.
    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool, StorageError>;

    /// Every stored revocation (rows of a kind this version doesn't know are
    /// left out).
    async fn revocations(&self) -> Result<Vec<Revocation>, StorageError>;

    // ----------------------------- blocklists ----------------------------
    //
    // Shared PDQ blocklists: one record per list (its header), and one per
    // (list, hash) entry, stamped with the list version that last changed
    // it. A removed entry stays as a tombstone, so readers catching up from
    // a version drop it too; a tombstone keeps its hash and category, never
    // its reference. A list exists only once created: a missing list is
    // never read as an empty one.

    /// Create the list `list` (version 0, a new random epoch, no entries)
    /// unless it exists. Returns its header afterwards, this call's or the
    /// existing one's.
    async fn blocklist_create(&self, list: &str) -> Result<ListHeader, StorageError>;

    /// The header of `list`; `None` when it doesn't exist.
    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>, StorageError>;

    /// Add `adds` (or change their category or reference) and remove
    /// `removes` from `list`, as `actor`, in one transaction under one new
    /// version; a removed entry drops its reference. Hashes are normalized
    /// (lowercase); one listed twice is refused with
    /// [`StorageError::Invalid`]. Entries that already are as asked are left
    /// alone, and a write that changes nothing leaves the version too. Fails
    /// with [`StorageError::NoSuchList`], writing nothing, when `list`
    /// doesn't exist; with [`StorageError::Contended`] when it kept
    /// conflicting with other writers (worth retrying later).
    ///
    /// The write is idempotent, so it is safe to run again after an error
    /// whose outcome is unknown (a lost answer); but then it may report
    /// `changed: 0` for a write that did land (see [`ListVersion`]). A
    /// caller that must see its write catches up from the version it last
    /// read, rather than taking the returned version to be its own.
    async fn blocklist_apply(
        &self,
        list: &str,
        adds: &[BlockedHash],
        removes: &[String],
        actor: &str,
    ) -> Result<ListVersion, StorageError>;

    /// Remove every active entry of `list` whose reference is `reference`
    /// (compared exactly), as `actor`, in one transaction under one new
    /// version, however many there are; rows of the wrong shape are left
    /// alone. Returns the write, as [`Storage::blocklist_apply`] does, and
    /// the hashes it removed (in hash order). Removing nothing leaves the
    /// version. Fails with [`StorageError::Invalid`] for an empty
    /// `reference`, and as [`Storage::blocklist_apply`] does otherwise.
    async fn blocklist_remove_reference(
        &self,
        list: &str,
        reference: &str,
        actor: &str,
    ) -> Result<(ListVersion, Vec<String>), StorageError>;

    /// Up to `limit` entries of `list` changed after `after` (a version and
    /// a hash, compared lowercased: `(0, "")` for all), removals included,
    /// in (version, hash) order. Rows of the wrong shape (written by hand) are left out. Read
    /// until a page comes back empty; empty for a list that doesn't exist.
    async fn blocklist_changes(
        &self,
        list: &str,
        after: (u64, &str),
        limit: usize,
    ) -> Result<Vec<BlocklistChange>, StorageError>;

    /// Up to `limit` active (not removed) entries of `list` after the hash
    /// `after_hash` (compared lowercased; from the start with `None`), in
    /// hash order. Rows of the
    /// wrong shape are left out; empty for a list that doesn't exist.
    async fn blocklist_page(
        &self,
        list: &str,
        after_hash: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BlockedHash>, StorageError>;

    /// The active (not removed) entry of `list` for `hash` (compared
    /// lowercased), read by its key. `None` when the list doesn't have it,
    /// has removed it, or doesn't exist; a row of the wrong shape reads as
    /// none too.
    async fn blocklist_get(
        &self,
        list: &str,
        hash: &str,
    ) -> Result<Option<BlockedHash>, StorageError>;
}

/// Open the configured backend and run migrations. Returns a trait object so the
/// rest of the app stays backend-agnostic.
pub async fn open(db: &DatabaseConfig) -> Result<Arc<dyn Storage>, StorageError> {
    match db.backend {
        Backend::Sqlite => {
            let cfg = db.sqlite.clone().unwrap_or_default();
            let store = SqliteStorage::connect(&cfg).await?;
            store.migrate().await?;
            Ok(Arc::new(store))
        }
        Backend::Postgres => Err(StorageError::UnsupportedBackend("postgres".into())),
        Backend::Surrealdb => {
            let cfg = db.surrealdb.clone().ok_or_else(|| {
                StorageError::Surreal(
                    "backend is 'surrealdb' but [database.surrealdb] is missing".into(),
                )
            })?;
            // The migration has no limit: defining an index over existing rows
            // builds it first.
            let store = connect_surreal(db, &cfg).await?;
            store.migrate().await?;
            Ok(Arc::new(store))
        }
    }
}

/// Connect to SurrealDB within `[database].timeout`, so a host that doesn't
/// answer fails the start instead of hanging it.
async fn connect_surreal(
    db: &DatabaseConfig,
    cfg: &apollo_config::SurrealdbConfig,
) -> Result<SurrealStorage, StorageError> {
    let connect = SurrealStorage::connect(cfg);
    match db.timeout {
        0 => connect.await,
        secs => {
            let limit = std::time::Duration::from_secs(secs.into());
            tokio::time::timeout(limit, connect)
                .await
                .unwrap_or(Err(StorageError::Timeout(limit)))
        }
    }
}

/// The configured database when instances may share it (SurrealDB), for the
/// CLI's auth commands: connected within `[database].timeout`, with only the
/// auth tables defined (no full migration). `None` for SQLite, which opens no
/// file.
pub async fn connect_shared(db: &DatabaseConfig) -> Result<Option<Arc<dyn Storage>>, StorageError> {
    match db.backend {
        Backend::Sqlite => Ok(None),
        Backend::Postgres => Err(StorageError::UnsupportedBackend("postgres".into())),
        Backend::Surrealdb => {
            let cfg = db.surrealdb.clone().ok_or_else(|| {
                StorageError::Surreal(
                    "backend is 'surrealdb' but [database.surrealdb] is missing".into(),
                )
            })?;
            let store = connect_surreal(db, &cfg).await?;
            store.define_auth_tables().await?;
            Ok(Some(Arc::new(store)))
        }
    }
}
