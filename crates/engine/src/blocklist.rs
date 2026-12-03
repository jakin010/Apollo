//! Shared PDQ blocklists: this instance's copy of each list in the database
//! that its `pdq` models with `hash_source = "database"` match against, kept
//! in step with the database.
//!
//! Each list has a [`ListHandle`]: its copy (a [`PdqHashIndex`] at a version
//! of the list), or none until it first loads. A task takes the copy once per
//! model run (once per video scan segment), so all of an input is matched
//! against one version; a model whose list never loaded fails as unavailable
//! rather than match against nothing. Handles live in the engine, not in the
//! reloadable snapshot, so a reload keeps them.
//!
//! The copy follows the database:
//! - at startup, [`Engine::load_blocklists`] loads every list in full, before
//!   any task runs; a list that can't be read fails the start, and one not
//!   in the database yet stays unloaded until it is created;
//! - every `[blocklist].poll_secs`, each list's header is read, and the
//!   changes after the copy's version are read by `(version, hash)` cursor
//!   until none are left, then published together (a list not loaded yet
//!   loads in full);
//! - a write through this instance applies to its copy before it returns
//!   (read your writes): on the copy directly when the write went to the
//!   copy's list (same epoch) at the version just after the copy's,
//!   otherwise by reading the changes as a poll does. Should that read fail,
//!   or the copy have diverged (below), the write stands but the copy doesn't
//!   have it yet: counted as a failed sync, like a failed poll.
//!
//! Syncs and local applies of a list are serialized, and a copy is only
//! replaced by a higher version. Each database read of a sync waits at most
//! `[database].timeout` (30 s when that is 0), so a sync the database doesn't
//! answer fails rather than hold the list. A list missing from the database
//! is never loaded over the copy: the copy stays, and each pass counts a sync
//! failure until it is back. A list that diverged from the copy (another
//! epoch: recreated, or another database; or a version behind the copy's: a
//! restored database) is never loaded over or merged into the copy either,
//! and that is for good: once seen, by a poll or by a write through this
//! instance, every later pass and write fails and counts until a restart
//! loads the list afresh, even after the database's version catches up with
//! the copy's (its history differs). A restore is only seen while the
//! database's version is behind the copy's (or by a write through this
//! instance); one whose version catches up between two polls isn't, so
//! restart the instances after restoring a database.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use apollo_config::{Config, HashSource, ModelConfig};
use apollo_domain::{
    BlockedHash, BlocklistChange, Classification, ListHeader, ModelOutput, PerceptualHash, Task,
    TaskState,
};
use apollo_inference::{PdqHash, PdqHashIndex, PdqListEntry};
use apollo_storage::{ListVersion, Storage, StorageError};

use crate::error::EngineError;
use crate::{Engine, joined};

/// Entries read per page while syncing a list.
const SYNC_PAGE: usize = 5_000;

/// Most hashes one blocklist write from a client adds or removes by hash
/// (`AddHashes`, `RemoveHashes`, `AddTaskHashes`).
pub const BLOCKLIST_WRITE_MAX: usize = 5_000;

/// Which of a finished task's PDQ hashes [`Engine::blocklist_add_task`]
/// adds; the default selects all of them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskHashes {
    /// Only the hashes of this model's results (by label); `None` for every
    /// result's.
    pub model: Option<String>,
    /// Only these of the selected hashes, in this order (either case, each
    /// once); empty for all of them.
    pub hashes: Vec<String>,
    /// Only a video's frame hashes taken from `.0` to `.1` seconds into it
    /// (both included), leaving out an image's hash; `None` for no time
    /// filter.
    pub between: Option<(f64, f64)>,
}

/// The PDQ hashes of `task`'s results that `pick` selects, normalized
/// (lowercase), each once, in the order the task has them (items in order,
/// results by label, then each result's own order) or, given
/// [`TaskHashes::hashes`], in that order. Only `pdq` models with
/// `emit_hashes` return hashes: an image's in its classification, a video
/// scan's distinct frame hashes in its aggregated result.
///
/// Errors name a hash by its place in `pick.hashes`, never by the hash:
/// [`EngineError::Invalid`] for a model the task has no result of, and for
/// a hash in `pick.hashes` that isn't a PDQ hash, repeats an earlier one, or
/// isn't among those selected by the model and time range;
/// [`EngineError::Precondition`] when the results selected have no hashes,
/// or none in the time range.
pub fn task_hashes(task: &Task, pick: &TaskHashes) -> Result<Vec<String>, EngineError> {
    let id = &task.id;
    let mut ran = false;
    // Each hash with whether it is a video frame's.
    let mut found: Vec<(&PerceptualHash, bool)> = Vec::new();
    for item in &task.items {
        for (label, result) in &item.results {
            if pick.model.as_ref().is_some_and(|m| m != label) {
                continue;
            }
            ran = true;
            match &result.output {
                Some(ModelOutput::Classification(c)) => {
                    found.extend(c.hashes.iter().map(|h| (h, false)))
                }
                Some(ModelOutput::Scan(s)) => {
                    found.extend(s.aggregated.hashes.iter().map(|h| (h, true)))
                }
                _ => {}
            }
        }
    }
    if let Some(model) = &pick.model
        && !ran
    {
        return Err(EngineError::Invalid(format!(
            "task '{id}' has no result of model '{model}'"
        )));
    }
    if found.is_empty() {
        let of = match &pick.model {
            Some(model) => format!("model '{model}' returned no PDQ hashes for task '{id}'"),
            None => format!("task '{id}' has no PDQ hashes"),
        };
        return Err(EngineError::Precondition(format!(
            "{of}: only `pdq` models with `emit_hashes` return them"
        )));
    }
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for (h, video) in found {
        if let Some((from, to)) = pick.between
            && !(video && h.at >= from && h.at <= to)
        {
            continue;
        }
        if let Some(hash) = apollo_domain::blocklist::normalize_hash(&h.hash)
            && seen.insert(hash.clone())
        {
            selected.push(hash);
        }
    }
    if selected.is_empty() {
        return Err(EngineError::Precondition(match pick.between {
            Some((from, to)) => format!(
                "no PDQ hash of task '{id}' is of a video frame from {from} to {to} seconds"
            ),
            None => format!("task '{id}' has no PDQ hashes it can add"),
        }));
    }
    if pick.hashes.is_empty() {
        return Ok(selected);
    }
    let mut asked = HashSet::new();
    pick.hashes
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let hash = apollo_domain::blocklist::normalize_hash(h).ok_or_else(|| {
                EngineError::Invalid(format!("hashes[{i}] is not a PDQ hash (64 hex digits)"))
            })?;
            if !asked.insert(hash.clone()) {
                return Err(EngineError::Invalid(format!(
                    "hashes[{i}] repeats an earlier hash"
                )));
            }
            if !seen.contains(&hash) {
                return Err(EngineError::Invalid(format!(
                    "hashes[{i}] is not among the PDQ hashes selected from task '{id}'"
                )));
            }
            Ok(hash)
        })
        .collect()
}

/// The longest one database read of a sync waits when `[database].timeout`
/// is 0 (no limit): a sync holds its list's lock, so it must end.
const SYNC_READ_LIMIT: Duration = Duration::from_secs(30);

/// The lists this instance keeps copies of.
#[derive(Default)]
pub(crate) struct Blocklists(Mutex<BTreeMap<String, Arc<ListHandle>>>);

/// One list's copy.
pub(crate) struct ListHandle {
    name: String,
    /// `None` until the list first loads.
    copy: RwLock<Option<Arc<PdqHashIndex>>>,
    /// Serializes syncs and local applies, so versions are applied in order.
    sync: tokio::sync::Mutex<()>,
    /// The last sync failed: logged once, until one succeeds.
    failing: AtomicBool,
    /// Why the database's list is no longer the one the copy follows
    /// (another epoch, or a version that went back), once seen: for good,
    /// so the copy never resumes following, or mixes in, another history.
    diverged: Mutex<Option<String>>,
}

impl ListHandle {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            copy: RwLock::new(None),
            sync: tokio::sync::Mutex::new(()),
            failing: AtomicBool::new(false),
            diverged: Mutex::new(None),
        }
    }

    /// The error every sync and write of a diverged list fails with, if the
    /// list diverged.
    fn divergence(&self) -> Option<EngineError> {
        self.diverged
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .map(EngineError::Blocklist)
    }

    /// Mark the list diverged from the copy, for `why` (kept if it already
    /// was), and the error for it. Logged when first seen.
    fn diverge(&self, why: String) -> EngineError {
        let mut diverged = self.diverged.lock().unwrap_or_else(|e| e.into_inner());
        if diverged.is_none() {
            tracing::error!(
                list = %self.name,
                error = %why,
                "blocklist diverged from this instance's copy; matching against the copy, \
                 which no longer follows the database, until a restart"
            );
        }
        EngineError::Blocklist(diverged.get_or_insert(why).clone())
    }

    /// The copy, if the list has loaded.
    pub(crate) fn copy(&self) -> Option<Arc<PdqHashIndex>> {
        self.copy.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replace the copy with `index`, if it is newer (or the list hadn't
    /// loaded). Returns whether it did.
    fn publish(&self, index: PdqHashIndex) -> bool {
        let mut copy = self.copy.write().unwrap_or_else(|e| e.into_inner());
        if copy
            .as_ref()
            .is_some_and(|c| c.version() >= index.version())
        {
            return false;
        }
        *copy = Some(Arc::new(index));
        true
    }
}

/// A database list as one model run matches against it: the copy taken for
/// the run, and the model's config at the start of the run, so a reload
/// partway doesn't change how the rest of the input is matched.
pub(crate) struct RunList {
    model: Arc<ModelConfig>,
    copy: Arc<PdqHashIndex>,
}

/// One list's state, for `apollo status` and the metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlocklistStatus {
    pub list: String,
    /// The version of this instance's copy; `None` until it loads.
    pub version: Option<u64>,
    /// Entries in the copy.
    pub entries: usize,
    /// The list's version in the database, when status could read it.
    pub stored_version: Option<u64>,
    /// Syncs that failed since start.
    pub sync_failures: u64,
}

/// The database lists `config`'s enabled models match against, each with
/// the category ids those models name.
pub(crate) fn configured_lists(config: &Config) -> BTreeMap<String, BTreeSet<u32>> {
    let mut lists: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for model in config.models.values().filter(|m| m.enabled) {
        if let Some(list) = database_list(model) {
            lists.entry(list.to_string()).or_default().extend(
                model
                    .categories
                    .keys()
                    .filter_map(|id| id.parse::<u32>().ok()),
            );
        }
    }
    lists
}

/// The database list `model` matches against, if it has one.
pub(crate) fn database_list(model: &ModelConfig) -> Option<&str> {
    (model.hash_source == Some(HashSource::Database))
        .then_some(model.list.as_deref())
        .flatten()
}

/// The error for a list that isn't in the database.
fn missing_list(name: &str) -> EngineError {
    EngineError::Blocklist(format!(
        "blocklist '{name}' does not exist in the database (create it first)"
    ))
}

/// The error for a list in the database with another epoch than the copy.
fn another_list(name: &str) -> String {
    format!(
        "blocklist '{name}' in the database is another list than the one loaded \
         (recreated, or another database); restart to load it"
    )
}

/// `hash` as a [`PdqHash`]; `None` for a stored hash of the wrong shape
/// (storage leaves those out).
fn parse_hash(hash: &str) -> Option<PdqHash> {
    hash.parse().ok()
}

/// `index` with `changes` (by hash: the new category, or `None` for a
/// removal) applied, at `version`. `index`'s entries are in hash order, one
/// per hash, as every copy's are, and so are the result's.
fn with_changes(
    index: &PdqHashIndex,
    version: u64,
    changes: BTreeMap<PdqHash, Option<u32>>,
) -> PdqHashIndex {
    let old = index.entries();
    let mut entries = Vec::with_capacity(old.len() + changes.len());
    let mut changes = changes.into_iter().peekable();
    let mut i = 0;
    loop {
        let next_old = old.get(i);
        let take_change = match (next_old, changes.peek()) {
            (None, None) => break,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (Some(e), Some((h, _))) => *h <= e.hash,
        };
        if take_change {
            let (hash, category) = changes.next().expect("peeked");
            if next_old.is_some_and(|e| e.hash == hash) {
                i += 1;
            }
            if let Some(category) = category {
                entries.push(PdqListEntry { hash, category });
            }
        } else {
            entries.push(old[i]);
            i += 1;
        }
    }
    PdqHashIndex::new(version, index.epoch(), entries)
}

impl Engine {
    /// The handle of list `name`, made on first use.
    fn list_handle(&self, name: &str) -> Arc<ListHandle> {
        Arc::clone(
            self.inner
                .blocklists
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(name.to_string())
                .or_insert_with(|| Arc::new(ListHandle::new(name))),
        )
    }

    /// The copy of the list model `label` (configured as `model`) matches
    /// against, for one run of it: `None` for a model without a database
    /// list; unavailable while the list hasn't loaded, so the input isn't
    /// matched against nothing.
    pub(crate) fn blocklist_copy(
        &self,
        model: &ModelConfig,
        label: &str,
    ) -> Result<Option<RunList>, EngineError> {
        let Some(list) = database_list(model) else {
            return Ok(None);
        };
        match self.list_handle(list).copy() {
            Some(copy) => Ok(Some(RunList {
                model: Arc::new(model.clone()),
                copy,
            })),
            None => Err(EngineError::ModelUnavailable(format!(
                "model '{label}': its blocklist '{list}' hasn't loaded from the database yet"
            ))),
        }
    }

    /// Match `classifications` from a run of a `pdq` model with a database
    /// list against `list`, on the blocking pool.
    pub(crate) async fn match_blocklist(
        &self,
        list: &RunList,
        mut classifications: Vec<Classification>,
    ) -> Result<Vec<Classification>, EngineError> {
        let (model, copy) = (Arc::clone(&list.model), Arc::clone(&list.copy));
        tokio::task::spawn_blocking(move || {
            for c in &mut classifications {
                apollo_inference::match_pdq_hashes(&model, &copy, c)
                    .map_err(|e| EngineError::Inference(e.to_string()))?;
            }
            Ok(classifications)
        })
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?
    }

    /// Load every list the config's models match against, in full, from the
    /// database: the startup step before tasks run. A list not in the
    /// database yet stays unloaded (its models' tasks fail as unavailable)
    /// until it is created, through this instance or another; this counts
    /// and logs as a failed sync. Any other failure (the database doesn't
    /// answer, say) fails the load, so the instance doesn't start matching
    /// against less than the list.
    pub async fn load_blocklists(&self) -> Result<(), EngineError> {
        let storage = self.inner.storage.as_ref();
        for (name, categories) in configured_lists(&self.config()) {
            let handle = self.list_handle(&name);
            let _sync = handle.sync.lock().await;
            if self
                .sync_read(storage.blocklist_header(&name))
                .await?
                .is_none()
            {
                self.note_sync(&handle, Err(missing_list(&name)));
                continue;
            }
            self.sync_list(storage, &handle, &categories)
                .await
                .inspect_err(|_| self.inner.metrics.blocklist(&name).sync_failed())?;
            let copy = handle.copy().expect("a list that synced has a copy");
            tracing::info!(
                list = %name,
                version = copy.version(),
                entries = copy.len(),
                "loaded blocklist"
            );
        }
        Ok(())
    }

    /// Start syncing the lists every `[blocklist].poll_secs`. The wait is
    /// slept a second at a time against the current config, so a reload
    /// that shortens it applies within a second. On SQLite, only this
    /// instance writes, but a pass is one cheap header read per list unless
    /// something changed.
    pub(crate) fn spawn_blocklist_sync(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            loop {
                let mut waited = 0;
                while waited < engine.config().blocklist.poll_secs {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    waited += 1;
                }
                engine.sync_blocklists().await;
            }
        });
    }

    /// One sync pass over the configured lists. A failure keeps the list's
    /// copy as it is and counts, and is logged once until a pass succeeds.
    /// Copies of lists no model matches against any more are dropped.
    pub(crate) async fn sync_blocklists(&self) {
        let lists = configured_lists(&self.config());
        self.inner
            .blocklists
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|name, _| lists.contains_key(name));
        for (name, categories) in &lists {
            let handle = self.list_handle(name);
            let _sync = handle.sync.lock().await;
            let result = self
                .sync_list(self.inner.storage.as_ref(), &handle, categories)
                .await;
            self.note_sync(&handle, result);
        }
    }

    /// Count and log a sync's outcome: a failure once, and the recovery.
    fn note_sync(&self, handle: &ListHandle, result: Result<(), EngineError>) {
        match result {
            Ok(()) => {
                if handle.failing.swap(false, Ordering::SeqCst) {
                    tracing::info!(list = %handle.name, "blocklist syncing again");
                }
            }
            Err(e) => {
                self.inner.metrics.blocklist(&handle.name).sync_failed();
                if !handle.failing.swap(true, Ordering::SeqCst) {
                    tracing::warn!(
                        list = %handle.name,
                        version = handle.copy().map(|c| c.version()),
                        error = %e,
                        "blocklist sync failed; matching against the copy this instance has \
                         until it succeeds"
                    );
                }
            }
        }
    }

    /// `read`, given at most `[database].timeout` (or [`SYNC_READ_LIMIT`]).
    async fn sync_read<T>(
        &self,
        read: impl std::future::Future<Output = Result<T, StorageError>>,
    ) -> Result<T, EngineError> {
        let limit = match self.config().database.timeout {
            0 => SYNC_READ_LIMIT,
            secs => Duration::from_secs(secs.into()),
        };
        tokio::time::timeout(limit, read)
            .await
            .unwrap_or(Err(StorageError::Timeout(limit)))
            .map_err(EngineError::from)
    }

    /// Bring `handle`'s copy up to the database's list, read from `storage`:
    /// in full when it has none (or removals it needs were purged), otherwise
    /// the changes after its version. `categories`: the ids the models name.
    /// The caller holds `handle.sync`.
    pub(crate) async fn sync_list(
        &self,
        storage: &dyn Storage,
        handle: &ListHandle,
        categories: &BTreeSet<u32>,
    ) -> Result<(), EngineError> {
        let name = handle.name.as_str();
        if let Some(e) = handle.divergence() {
            return Err(e);
        }
        let header = self
            .sync_read(storage.blocklist_header(name))
            .await?
            .ok_or_else(|| missing_list(name))?;
        let Some(copy) = handle.copy() else {
            return self.load_list(storage, handle, header, categories).await;
        };
        if header.epoch != copy.epoch() {
            return Err(handle.diverge(another_list(name)));
        }
        if header.version < copy.version() {
            return Err(handle.diverge(format!(
                "blocklist '{name}' went back to version {} in the database, behind the {} \
                 loaded (a restored database?); restart to load it",
                header.version,
                copy.version()
            )));
        }
        // Same epoch, same version: the same list, as far as can be told
        // (a restore caught up since the last look isn't seen).
        if header.version == copy.version() {
            return Ok(());
        }
        if header.purged_version > copy.version() {
            // Removals the copy needs were purged: only a full load has them.
            return self.load_list(storage, handle, header, categories).await;
        }
        let mut changes = BTreeMap::new();
        let mut unknown = 0;
        // After every row of the copy's version: hashes are never empty, so
        // `(v + 1, "")` comes before every row of a later version.
        let mut cursor = (copy.version() + 1, String::new());
        // Every version up to the header's was committed before it was read,
        // even one whose rows were all left out as malformed; rows of later
        // versions may come in too.
        let mut top = header.version;
        loop {
            let page = self
                .sync_read(storage.blocklist_changes(name, (cursor.0, &cursor.1), SYNC_PAGE))
                .await?;
            let Some(last) = page.last() else { break };
            cursor = (last.version, last.entry.hash.clone());
            for BlocklistChange {
                entry,
                removed,
                version,
            } in page
            {
                let Some(hash) = parse_hash(&entry.hash) else {
                    continue;
                };
                top = top.max(version);
                if !removed && !categories.contains(&entry.category) {
                    unknown += 1;
                }
                changes.insert(hash, (!removed).then_some(entry.category));
            }
        }
        self.note_unknown(name, unknown);
        handle.publish(with_changes(&copy, top, changes));
        Ok(())
    }

    /// Load `handle`'s list in full, at `header`'s version: entries written
    /// while it reads may or may not be in it, and the next sync reads them
    /// again from that version.
    async fn load_list(
        &self,
        storage: &dyn Storage,
        handle: &ListHandle,
        header: ListHeader,
        categories: &BTreeSet<u32>,
    ) -> Result<(), EngineError> {
        let name = handle.name.as_str();
        // The stored count may be anything (edited by hand): bounded.
        let expected = header.count.min(self.config().blocklist.max_entries);
        let mut entries = Vec::with_capacity(usize::try_from(expected).unwrap_or(0));
        let mut unknown = 0;
        let mut after: Option<String> = None;
        loop {
            let page = self
                .sync_read(storage.blocklist_page(name, after.as_deref(), SYNC_PAGE))
                .await?;
            let Some(last) = page.last() else { break };
            after = Some(last.hash.clone());
            for entry in page {
                if let Some(hash) = parse_hash(&entry.hash) {
                    if !categories.contains(&entry.category) {
                        unknown += 1;
                    }
                    entries.push(PdqListEntry {
                        hash,
                        category: entry.category,
                    });
                }
            }
        }
        self.note_unknown(name, unknown);
        entries.sort_by_key(|e| e.hash);
        entries.dedup_by_key(|e| e.hash);
        let index = PdqHashIndex::new(header.version, header.epoch, entries);
        // A copy loaded over a newer one (purged removals) replaces it too.
        *handle.copy.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(index));
        Ok(())
    }

    /// Count `n` entries of `list` whose category no model here names. They
    /// still match, under their id with no name.
    fn note_unknown(&self, list: &str, n: u64) {
        if n == 0 {
            return;
        }
        self.inner
            .metrics
            .blocklist(list)
            .unknown_categories
            .fetch_add(n, Ordering::Relaxed);
        tracing::warn!(
            list = %list,
            entries = n,
            "blocklist entries have a category no model here names; they match under their id, \
             without a name"
        );
    }

    /// The handle of `list` for a client's call: one this instance's models
    /// match against, with the category ids they name.
    fn served_list(&self, list: &str) -> Result<(Arc<ListHandle>, BTreeSet<u32>), EngineError> {
        let categories = configured_lists(&self.config())
            .remove(list)
            .ok_or_else(|| EngineError::UnknownList(list.to_string()))?;
        Ok((self.list_handle(list), categories))
    }

    /// Create the list `list` in the database (version 0, no entries) unless
    /// it exists, as `actor`, and load it here. Returns its header. Only for
    /// a list this instance's models match against.
    pub async fn blocklist_create(
        &self,
        list: &str,
        actor: &str,
    ) -> Result<ListHeader, EngineError> {
        let (handle, categories) = self.served_list(list)?;
        let engine = self.clone();
        let created = tokio::spawn(async move {
            let header = engine.inner.storage.blocklist_create(&handle.name).await?;
            let _sync = handle.sync.lock().await;
            let synced = engine
                .sync_list(engine.inner.storage.as_ref(), &handle, &categories)
                .await;
            engine.note_sync(&handle, synced);
            Ok(header)
        });
        let header = self.within(joined(created)).await?;
        tracing::info!(
            subject = %actor,
            list = %list,
            epoch = %header.epoch,
            version = header.version,
            "blocklist created"
        );
        Ok(header)
    }

    /// Add `adds` to `list` (or change their category or reference), as
    /// `actor`: see [`Engine::blocklist_write`].
    pub async fn blocklist_add(
        &self,
        list: &str,
        adds: Vec<BlockedHash>,
        actor: &str,
    ) -> Result<ListVersion, EngineError> {
        self.blocklist_write(list, adds, Vec::new(), actor).await
    }

    /// Remove `removes` (hashes) from `list`, as `actor`: see
    /// [`Engine::blocklist_write`].
    pub async fn blocklist_remove(
        &self,
        list: &str,
        removes: Vec<String>,
        actor: &str,
    ) -> Result<ListVersion, EngineError> {
        self.blocklist_write(list, Vec::new(), removes, actor).await
    }

    /// Remove every entry of `list` whose reference is `reference` (compared
    /// exactly), as `actor`, under one new version, however many there are;
    /// removing none makes no version. As with [`Engine::blocklist_write`],
    /// the removal applies to this instance's copy before this returns, and
    /// runs in a task of its own.
    pub async fn blocklist_remove_reference(
        &self,
        list: &str,
        reference: &str,
        actor: &str,
    ) -> Result<ListVersion, EngineError> {
        let (handle, categories) = self.served_list(list)?;
        let engine = self.clone();
        let (reference, actor) = (reference.to_string(), actor.to_string());
        let written = tokio::spawn(async move {
            let before = handle.copy().map(|c| c.version());
            let (written, removed) = engine
                .inner
                .storage
                .blocklist_remove_reference(&handle.name, &reference, &actor)
                .await?;
            // The reference stays out of the log, like hashes.
            tracing::info!(
                subject = %actor,
                list = %handle.name,
                changed = written.changed,
                version = written.version,
                "blocklist entries removed by reference"
            );
            engine
                .apply_written(&handle, &categories, &[], &removed, before, &written)
                .await;
            Ok(written)
        });
        self.within(joined(written)).await
    }

    /// Add the PDQ hashes of `task` that `pick` selects (see [`task_hashes`])
    /// to `list`, each as `category` with `reference`, as `actor`: a
    /// [`Engine::blocklist_add`] of them. Refused, before anything is
    /// written and in this order, for a task that isn't
    /// [`TaskState::Completed`] ([`EngineError::Precondition`]), a category
    /// the models matching `list` don't name ([`EngineError::Invalid`]), a
    /// selection [`task_hashes`] refuses, and a selection of more than
    /// [`BLOCKLIST_WRITE_MAX`] hashes ([`EngineError::Invalid`]). Whether the
    /// caller may read `task` is for the caller to check.
    pub async fn blocklist_add_task(
        &self,
        list: &str,
        task: &Task,
        pick: &TaskHashes,
        category: u32,
        reference: Option<String>,
        actor: &str,
    ) -> Result<ListVersion, EngineError> {
        let (_, categories) = self.served_list(list)?;
        if task.state != TaskState::Completed {
            return Err(EngineError::Precondition(format!(
                "task '{}' is {}: only a completed task's hashes can be added",
                task.id,
                task.state.as_str()
            )));
        }
        if !categories.contains(&category) {
            return Err(EngineError::Invalid(format!(
                "category {category} is not one of the categories of the models matching \
                 blocklist '{list}'"
            )));
        }
        let hashes = task_hashes(task, pick)?;
        if hashes.len() > BLOCKLIST_WRITE_MAX {
            return Err(EngineError::Invalid(format!(
                "{} hashes selected from task '{}'; at most {BLOCKLIST_WRITE_MAX} in one call: \
                 narrow it with `model`, `hashes`, `from` and `to`",
                hashes.len(),
                task.id
            )));
        }
        let adds = hashes
            .into_iter()
            .map(|hash| BlockedHash {
                hash,
                category,
                reference: reference.clone(),
            })
            .collect();
        self.blocklist_add(list, adds, actor).await
    }

    /// Write to `list`, one this instance's models match against, under one
    /// new version, and apply the write to this instance's copy before
    /// returning, so tasks started after it see it. Adds must use categories
    /// those models name, and must not take the copy past
    /// `[blocklist].max_entries`; errors name an add by its place in `adds`
    /// as `hashes[i]`, the request's field. The write runs in a task of its
    /// own, so a caller that stops waiting doesn't cut it short. Should
    /// bringing the copy up fail (the database stops answering after the
    /// write, or the list diverged from the copy), the write stands and is
    /// returned, but the copy doesn't have it: that counts as a failed sync,
    /// and the next successful poll catches up (never, for a diverged list).
    pub async fn blocklist_write(
        &self,
        list: &str,
        adds: Vec<BlockedHash>,
        removes: Vec<String>,
        actor: &str,
    ) -> Result<ListVersion, EngineError> {
        let (handle, categories) = self.served_list(list)?;
        if let Some((i, a)) = adds
            .iter()
            .enumerate()
            .find(|(_, a)| !categories.contains(&a.category))
        {
            return Err(EngineError::Config(format!(
                "hashes[{i}]: category {} is not one of the categories of the models matching \
                 blocklist '{list}'",
                a.category
            )));
        }
        self.check_list_room(&handle, &adds).await?;

        let engine = self.clone();
        let actor = actor.to_string();
        let (n_adds, n_removes) = (adds.len(), removes.len());
        let written = tokio::spawn(async move {
            // The copy's version before the write: the write's must come
            // after it, unless the database went back.
            let before = handle.copy().map(|c| c.version());
            let written = engine
                .inner
                .storage
                .blocklist_apply(&handle.name, &adds, &removes, &actor)
                .await?;
            tracing::info!(
                subject = %actor,
                list = %handle.name,
                adds = n_adds,
                removes = n_removes,
                changed = written.changed,
                version = written.version,
                "blocklist written"
            );
            engine
                .apply_written(&handle, &categories, &adds, &removes, before, &written)
                .await;
            Ok(written)
        });
        self.within(joined(written)).await
    }

    /// Bring `handle`'s copy to at least `written`'s version: the write
    /// itself when the copy is of the written list at the version before it,
    /// otherwise by syncing (other instances' writes came in between, or
    /// this was a write run again that changed nothing). `before`: the
    /// copy's version before the write. A write to another list (epoch), or
    /// at a version not after `before`, shows the list diverged from the
    /// copy. Whatever doesn't bring the copy up counts as a failed sync.
    async fn apply_written(
        &self,
        handle: &ListHandle,
        categories: &BTreeSet<u32>,
        adds: &[BlockedHash],
        removes: &[String],
        before: Option<u64>,
        written: &ListVersion,
    ) {
        let _sync = handle.sync.lock().await;
        match self
            .apply_written_locked(handle, categories, adds, removes, before, written)
            .await
        {
            // Brought up without reading the database: that says nothing of
            // whether polls succeed, so it leaves a failing list failing.
            Ok(false) => {}
            result => self.note_sync(handle, result.map(|_| ())),
        }
    }

    /// [`Engine::apply_written`], under `handle.sync`; `true` when it synced.
    async fn apply_written_locked(
        &self,
        handle: &ListHandle,
        categories: &BTreeSet<u32>,
        adds: &[BlockedHash],
        removes: &[String],
        before: Option<u64>,
        written: &ListVersion,
    ) -> Result<bool, EngineError> {
        if let Some(e) = handle.divergence() {
            return Err(e);
        }
        let name = handle.name.as_str();
        let copy = handle.copy();
        if let Some(copy) = &copy
            && written.epoch != copy.epoch()
        {
            return Err(handle.diverge(another_list(name)));
        }
        // Versions only grow: a write that changed something made one after
        // every version committed before it, the copy's included; one that
        // changed nothing reads the current one.
        if let Some(before) = before
            && written.version < before + u64::from(written.changed > 0)
        {
            return Err(handle.diverge(format!(
                "a write to blocklist '{name}' got version {} in the database, not after the \
                 {before} loaded (a restored database?); restart to load it",
                written.version
            )));
        }
        if copy
            .as_ref()
            .is_some_and(|c| c.version() >= written.version)
        {
            // A sync since the write read it.
            return Ok(false);
        }
        if let Some(copy) =
            copy.filter(|c| written.changed > 0 && c.version() + 1 == written.version)
        {
            let changes: Option<BTreeMap<PdqHash, Option<u32>>> = adds
                .iter()
                .map(|a| parse_hash(&a.hash).map(|h| (h, Some(a.category))))
                .chain(removes.iter().map(|r| parse_hash(r).map(|h| (h, None))))
                .collect();
            if let Some(changes) = changes {
                handle.publish(with_changes(&copy, written.version, changes));
                return Ok(false);
            }
        }
        self.sync_list(self.inner.storage.as_ref(), handle, categories)
            .await
            .map(|()| true)
    }

    /// Refuse adds that would take `handle`'s list past
    /// `[blocklist].max_entries`: checked against this instance's copy (or,
    /// before it loads, the database's count), so writers on several
    /// instances at once may pass it by a little.
    async fn check_list_room(
        &self,
        handle: &ListHandle,
        adds: &[BlockedHash],
    ) -> Result<(), EngineError> {
        let max = self.config().blocklist.max_entries;
        let after = match handle.copy() {
            Some(copy) => {
                let new = adds
                    .iter()
                    .filter(|a| {
                        parse_hash(&a.hash).is_none_or(|h| {
                            copy.entries().binary_search_by_key(&h, |e| e.hash).is_err()
                        })
                    })
                    .count();
                copy.len() as u64 + new as u64
            }
            None => {
                let count = self
                    .within(async {
                        Ok(self
                            .inner
                            .storage
                            .blocklist_header(&handle.name)
                            .await?
                            .map_or(0, |h| h.count))
                    })
                    .await?;
                count + adds.len() as u64
            }
        };
        if after > max {
            return Err(EngineError::ListFull(format!(
                "blocklist '{}' would hold {after} entries, over the {max} of \
                 [blocklist].max_entries",
                handle.name
            )));
        }
        Ok(())
    }

    /// Up to `limit` active entries of `list` after the hash `after_hash`
    /// (from the start with `None`), in hash order, read from the database,
    /// and the list's header (read first). Only for a list this instance's
    /// models match against.
    pub async fn blocklist_page(
        &self,
        list: &str,
        after_hash: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<BlockedHash>, ListHeader), EngineError> {
        self.served_list(list)?;
        self.within(async {
            let storage = &self.inner.storage;
            let header = storage
                .blocklist_header(list)
                .await?
                .ok_or_else(|| StorageError::NoSuchList(list.to_string()))?;
            let page = storage.blocklist_page(list, after_hash, limit).await?;
            Ok((page, header))
        })
        .await
    }

    /// The active entry of `list` for `hash` (compared lowercased), read from
    /// the database: `None` when the list doesn't have it (never added, or
    /// removed). Only for a list this instance's models match against.
    pub async fn blocklist_get(
        &self,
        list: &str,
        hash: &str,
    ) -> Result<Option<BlockedHash>, EngineError> {
        self.served_list(list)?;
        self.within(async {
            let storage = &self.inner.storage;
            let entry = storage.blocklist_get(list, hash).await?;
            // No entry: say so for a list that isn't there either.
            if entry.is_none() && storage.blocklist_header(list).await?.is_none() {
                return Err(StorageError::NoSuchList(list.to_string()).into());
            }
            Ok(entry)
        })
        .await
    }

    /// The header of `list` in the database. Only for a list this instance's
    /// models match against.
    pub async fn blocklist_version(&self, list: &str) -> Result<ListHeader, EngineError> {
        self.served_list(list)?;
        self.within(async {
            Ok(self
                .inner
                .storage
                .blocklist_header(list)
                .await?
                .ok_or_else(|| StorageError::NoSuchList(list.to_string()))?)
        })
        .await
    }

    /// The configured lists' state, each with its database version from
    /// `stored` (read by status).
    pub(crate) fn blocklist_status(&self, stored: &BTreeMap<String, u64>) -> Vec<BlocklistStatus> {
        configured_lists(&self.config())
            .into_keys()
            .map(|name| {
                let copy = self.list_handle(&name).copy();
                BlocklistStatus {
                    version: copy.as_ref().map(|c| c.version()),
                    entries: copy.as_ref().map_or(0, |c| c.len()),
                    stored_version: stored.get(&name).copied(),
                    sync_failures: self
                        .inner
                        .metrics
                        .blocklist(&name)
                        .sync_failures
                        .load(Ordering::Relaxed),
                    list: name,
                }
            })
            .collect()
    }
}

#[cfg(test)]
impl Engine {
    /// The version of this instance's copy of `list`, if it has one.
    pub(crate) fn blocklist_copy_version(&self, list: &str) -> Option<u64> {
        self.list_handle(list).copy().map(|c| c.version())
    }

    /// Whether this instance's copy of `list` holds `hash` (in any category).
    pub(crate) fn blocklist_copy_has(&self, list: &str, hash: &str) -> bool {
        let hash = parse_hash(hash).expect("a hash");
        self.list_handle(list)
            .copy()
            .is_some_and(|c| c.entries().iter().any(|e| e.hash == hash))
    }

    /// Sync `list` from `storage` now, as a poll would (counted and logged
    /// like one).
    pub(crate) async fn sync_blocklist_from(&self, storage: &dyn Storage, list: &str) {
        let categories = configured_lists(&self.config())
            .remove(list)
            .expect("a configured list");
        let handle = self.list_handle(list);
        let _sync = handle.sync.lock().await;
        let result = self.sync_list(storage, &handle, &categories).await;
        self.note_sync(&handle, result);
    }
}

/// Status's read of the configured lists' versions in the database. Best
/// effort: a list whose header can't be read is left out (and logged), so
/// it doesn't cost status the rest of its read.
pub(crate) async fn stored_versions(
    storage: &dyn Storage,
    config: &Config,
) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for name in configured_lists(config).into_keys() {
        match storage.blocklist_header(&name).await {
            Ok(Some(header)) => {
                out.insert(name, header.version);
            }
            Ok(None) => {}
            Err(e) => {
                tracing::debug!(list = %name, error = %e, "status: reading a blocklist's version")
            }
        }
    }
    out
}

/// One list's counters, kept by name across reloads.
#[derive(Default)]
pub(crate) struct ListMetrics {
    pub(crate) sync_failures: AtomicU64,
    pub(crate) unknown_categories: AtomicU64,
}

impl ListMetrics {
    fn sync_failed(&self) {
        self.sync_failures.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u64) -> PdqHash {
        PdqHash([n, 0, 0, 0])
    }

    fn entries(index: &PdqHashIndex) -> Vec<(u64, u32)> {
        index
            .entries()
            .iter()
            .map(|e| (e.hash.0[0], e.category))
            .collect()
    }

    #[test]
    fn changes_merge_into_a_copy_in_hash_order() {
        let copy = PdqHashIndex::new(
            3,
            "e",
            [1, 3, 5]
                .map(|n| PdqListEntry {
                    hash: h(n),
                    category: 1,
                })
                .to_vec(),
        );
        let changes = BTreeMap::from([
            (h(0), Some(2)),
            (h(3), None),
            (h(4), Some(2)),
            (h(5), Some(7)),
            (h(6), None),
            (h(9), Some(2)),
        ]);
        let next = with_changes(&copy, 5, changes);
        assert_eq!((next.version(), next.epoch()), (5, "e"));
        assert_eq!(entries(&next), [(0, 2), (1, 1), (4, 2), (5, 7), (9, 2)]);
        // Nothing to change.
        let same = with_changes(&copy, 4, BTreeMap::new());
        assert_eq!(entries(&same), entries(&copy));
    }

    #[test]
    fn a_copy_is_only_replaced_by_a_newer_one() {
        let handle = ListHandle::new("l");
        assert!(handle.copy().is_none());
        assert!(handle.publish(PdqHashIndex::new(2, "e", Vec::new())));
        assert!(!handle.publish(PdqHashIndex::new(2, "e", Vec::new())));
        assert!(!handle.publish(PdqHashIndex::new(1, "e", Vec::new())));
        assert!(handle.publish(PdqHashIndex::new(3, "e", Vec::new())));
        assert_eq!(handle.copy().unwrap().version(), 3);
    }

    #[test]
    fn only_enabled_database_models_name_lists() {
        let config = apollo_config::load::from_str(
            r#"
            [models.a]
            architecture = "pdq"
            hash_source = "database"
            list = "known"
            categories = { 1 = "x", 2 = "y" }
            [models.b]
            architecture = "pdq"
            hash_source = "database"
            list = "other"
            categories = { 3 = "z" }
            enabled = false
            [models.c]
            architecture = "vit"
            repo = "r"
            "#,
        )
        .unwrap();
        assert_eq!(
            configured_lists(&config),
            BTreeMap::from([("known".to_string(), BTreeSet::from([1, 2]))])
        );
    }
}
