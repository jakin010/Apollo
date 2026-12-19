//! Writing to a list, and bringing this instance's copy up to the write.

use std::collections::{BTreeMap, BTreeSet};

use apollo_domain::task::{Task, TaskState};
use apollo_domain::{BlockedHash, ListHeader};
use apollo_inference::PdqHash;
use apollo_storage::ListVersion;

use crate::blocklist::ListHandle;
use crate::blocklist::result_hashes::ResultHashes;
use crate::error::EngineError;
use crate::ext::JoinHandleExt;
use crate::lifecycle::Engine;

/// Most hashes one blocklist write from a client adds or removes by hash
/// (`AddHashes`, `RemoveHashes`, `AddTaskHashes`).
pub(crate) const BLOCKLIST_WRITE_MAX: usize = 5_000;

impl Engine {
    /// Create the list `list` in the database (version 0, no entries) unless
    /// it exists, as `actor`, and load it here. Returns its header. Only for
    /// a list this instance's models match against.
    pub async fn blocklist_create(
        &self, list: &str, actor: &str,
    ) -> Result<ListHeader, EngineError> {
        let (handle, categories) = self.served_list(list)?;
        let engine = self.clone();
        let created = tokio::spawn(async move {
            let header = engine.inner.store.blocklist_create(&handle.name).await?;
            let _sync = handle.sync.lock().await;
            let synced = engine
                .sync_list(engine.inner.store.as_ref(), &handle, &categories)
                .await;
            engine.note_sync(&handle, synced);
            Ok(header)
        });
        let header = self.within(created.joined()).await?;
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
        &self, list: &str, adds: Vec<BlockedHash>, actor: &str,
    ) -> Result<ListVersion, EngineError> {
        self.blocklist_write(list, adds, Vec::new(), actor).await
    }

    /// Remove `removes` (hashes) from `list`, as `actor`: see
    /// [`Engine::blocklist_write`].
    pub async fn blocklist_remove(
        &self, list: &str, removes: Vec<String>, actor: &str,
    ) -> Result<ListVersion, EngineError> {
        self.blocklist_write(list, Vec::new(), removes, actor).await
    }

    /// Remove every entry of `list` whose reference is `reference` (compared
    /// exactly), as `actor`, under one new version, however many there are;
    /// removing none makes no version. As with [`Engine::blocklist_write`],
    /// the removal applies to this instance's copy before this returns, and
    /// runs in a task of its own.
    pub async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<ListVersion, EngineError> {
        let (handle, categories) = self.served_list(list)?;
        let engine = self.clone();
        let (reference, actor) = (reference.to_string(), actor.to_string());
        let written = tokio::spawn(async move {
            let before = handle.copy().map(|c| c.version());
            let (written, removed) = engine
                .inner
                .store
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
        self.within(written.joined()).await
    }

    /// Add the PDQ hashes of `task`'s results that `pick` selects (see
    /// [`ResultHashes::of`]) to `list`, each as `category` with `reference`,
    /// as `actor`: a [`Engine::blocklist_add`] of them. `task` carries its
    /// results, as [`Engine::get`] reads it. Refused, before anything is
    /// written and in this order, for a task that isn't
    /// [`TaskState::Completed`] ([`EngineError::Precondition`]), a category
    /// the models matching `list` don't name ([`EngineError::Invalid`]), a
    /// selection [`ResultHashes::of`] refuses, and a selection of more than
    /// [`BLOCKLIST_WRITE_MAX`] hashes ([`EngineError::Invalid`]). Whether the
    /// caller may read `task` is for the caller to check.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the Blocklist service's AddTaskHashes calls it once it runs on the handle"
        )
    )]
    pub(crate) async fn blocklist_add_task(
        &self, list: &str, task: &Task, pick: &ResultHashes, category: u32,
        reference: Option<String>, actor: &str,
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
        let hashes = pick.of(task)?;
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
        &self, list: &str, adds: Vec<BlockedHash>, removes: Vec<String>, actor: &str,
    ) -> Result<ListVersion, EngineError> {
        let (handle, categories) = self.served_list(list)?;
        if let Some((i, a)) = adds
            .iter()
            .enumerate()
            .find(|(_, a)| !categories.contains(&a.category))
        {
            return Err(EngineError::Invalid(format!(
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
                .store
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
        self.within(written.joined()).await
    }

    /// Bring `handle`'s copy to at least `written`'s version: the write
    /// itself when the copy is of the written list at the version before it,
    /// otherwise by syncing (other instances' writes came in between, or
    /// this was a write run again that changed nothing). `before`: the
    /// copy's version before the write. A write to another list (epoch), or
    /// at a version not after `before`, shows the list diverged from the
    /// copy. Whatever doesn't bring the copy up counts as a failed sync.
    async fn apply_written(
        &self, handle: &ListHandle, categories: &BTreeSet<u32>, adds: &[BlockedHash],
        removes: &[String], before: Option<u64>, written: &ListVersion,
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
        &self, handle: &ListHandle, categories: &BTreeSet<u32>, adds: &[BlockedHash],
        removes: &[String], before: Option<u64>, written: &ListVersion,
    ) -> Result<bool, EngineError> {
        if let Some(e) = handle.divergence() {
            return Err(e);
        }
        let name = handle.name.as_str();
        let copy = handle.copy();
        if let Some(copy) = &copy
            && written.epoch != copy.epoch()
        {
            return Err(handle.diverge(handle.another_list()));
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
                .map(|a| a.hash.parse().ok().map(|h| (h, Some(a.category))))
                .chain(removes.iter().map(|r| r.parse().ok().map(|h| (h, None))))
                .collect();
            if let Some(changes) = changes {
                handle.apply(copy, written.version, changes).await?;
                return Ok(false);
            }
        }
        self.sync_list(self.inner.store.as_ref(), handle, categories)
            .await
            .map(|()| true)
    }

    /// Refuse adds that would take `handle`'s list past
    /// `[blocklist].max_entries`: checked against this instance's copy (or,
    /// before it loads, the database's count), so writers on several
    /// instances at once may pass it by a little.
    async fn check_list_room(
        &self, handle: &ListHandle, adds: &[BlockedHash],
    ) -> Result<(), EngineError> {
        let max = self.config().blocklist.max_entries;
        let after = match handle.copy() {
            Some(copy) => {
                let new = adds
                    .iter()
                    .filter(|a| {
                        a.hash.parse().ok().is_none_or(|h: PdqHash| {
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
                            .store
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
}
