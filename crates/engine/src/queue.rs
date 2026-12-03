//! Task submission lifecycle, startup recovery, and the maintenance timer.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use apollo_domain::{Input, Task, TaskError, TaskState};
use apollo_storage::Renewal;

use crate::aggregate;
use crate::error::EngineError;
use crate::lease::{MAX_RESUME_ATTEMPTS, Running, Scope};
use crate::{Engine, Phase, Reservation};

/// Upload files younger than this are never swept: one may still be arriving
/// (a `ClassifyStream`), here or at another instance sharing the directory.
const UPLOAD_SWEEP_AGE: Duration = Duration::from_secs(3600);

/// The upload files `task`'s items read.
fn upload_paths(task: &Task) -> impl Iterator<Item = PathBuf> + '_ {
    task.items.iter().filter_map(|item| match &item.input {
        Input::Bytes { path, .. } => Some(path.clone()),
        _ => None,
    })
}

/// Whether an upload sweep may remove a file: an old plain one. One that
/// can't be dated stays.
fn sweepable(meta: &std::fs::Metadata) -> bool {
    meta.is_file()
        && meta
            .modified()
            .ok()
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|age| age >= UPLOAD_SWEEP_AGE)
}

impl Engine {
    /// Startup recovery, run once before serving:
    /// 1. re-fire webhooks stranded by a crash between terminal-state and
    ///    delivery: on a shared database the ones nobody is delivering, and
    ///    one lease later (settled by then) also those whose claim lapsed, so
    ///    a crash's events are sent even with `redelivery_secs = 0`;
    /// 2. take over the unfinished tasks this instance may: on SQLite (one
    ///    process per database) every one; on a shared database the ones nobody
    ///    holds, and, from then on, every third of the lease, also the ones
    ///    whose holder stopped renewing its lease. A takeover of a claim that
    ///    was never handed back counts a resume attempt, failing the task once
    ///    it exceeds [`MAX_RESUME_ATTEMPTS`] (poison-task guard). A graceful
    ///    stop hands claims back (see [`Engine::hand_back`]), so it counts
    ///    none, unless the database doesn't answer within
    ///    [`HAND_BACK_LIMIT`](crate::HAND_BACK_LIMIT) or a second signal
    ///    stops a start without the hand-back: those claims lapse, and each
    ///    counts one.
    ///
    /// Returns the number of tasks taken over now.
    ///
    /// It runs in a task of its own, so a caller that stops waiting (a stop
    /// during startup drops this call) cuts no claim or write short:
    /// recovery goes on to its next safe point, as a takeover pass does once
    /// draining, and the hand-back waits for it.
    pub async fn recover(&self) -> Result<usize, EngineError> {
        let engine = self.clone();
        crate::joined(tokio::spawn(async move { engine.recover_here().await })).await
    }

    async fn recover_here(&self) -> Result<usize, EngineError> {
        self.redeliver_pending().await;
        if self.inner.storage.shared() {
            // Once settled, also those whose claim lapsed, until none is left
            // (a pass takes a limited number), whatever `redelivery_secs` is.
            let engine = self.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(engine.renew_every());
                tick.tick().await;
                let mut tries = 0;
                loop {
                    tick.tick().await;
                    // Drained by hand: wait for the undrain. A stop still
                    // ends it below.
                    let lc = engine.lifecycle();
                    if lc.drained() && lc.phase() < Phase::Draining {
                        continue;
                    }
                    if !engine.settled() {
                        tries += 1;
                        // Out of touch for long: the redelivery loop (or
                        // the next start) takes over.
                        if tries > 30 {
                            return;
                        }
                        continue;
                    }
                    if !engine.redeliver_pending().await {
                        // Drained by hand meanwhile: not done, so wait for
                        // the undrain.
                        if lc.drained() && lc.phase() < Phase::Draining {
                            continue;
                        }
                        return;
                    }
                }
            });
        }

        // Remove orphaned upload files: left by a task that finished but
        // crashed before its upload was deleted. Every unfinished task in the
        // database keeps its file, and young files are kept anyway.
        let tasks = self.inner.storage.load_incomplete_tasks().await?;
        for task in &tasks {
            self.note_uploads(task);
        }
        self.sweep_uploads(&tasks);

        // As long as `[database].timeout` says, like opening the database.
        let limit = match self.config().database.timeout {
            0 => None,
            secs => Some(Duration::from_secs(secs.into())),
        };
        let resumed = self.take_over(Scope::All, limit).await?;
        if self.inner.storage.shared() {
            self.spawn_takeover();
        }
        Ok(resumed)
    }

    /// Fail a task that keeps crashing the process: mark it failed, fail each
    /// unfinished item (so the wire reports an error and the webhook fires), and
    /// let the rollup remove its staged upload. Called on the claim's run
    /// handle, so its writes are fenced.
    pub(crate) async fn fail_poison_task(&self, task: &Task) -> Result<(), EngineError> {
        if !self
            .inner
            .storage
            .set_task_state(&task.id, TaskState::Failed, self.fence())
            .await?
        {
            // It finished meanwhile (elsewhere). If it was cancelled, its
            // items still finish, as cancelled; otherwise they ended already.
            if let Some(now) = self.inner.storage.get_task(&task.id).await?
                && now.state == TaskState::Cancelled
            {
                for (idx, item) in now.items.iter().enumerate() {
                    if !aggregate::item_terminal(item.state) {
                        self.cancel_item(&task.id, idx).await;
                    }
                }
            }
            return Ok(());
        }
        let err = TaskError::internal(format!(
            "task interrupted by {MAX_RESUME_ATTEMPTS} crashes; giving up"
        ));
        for (idx, item) in task.items.iter().enumerate() {
            if !aggregate::item_terminal(item.state) {
                self.fail_item(&task.id, idx, item, err.clone()).await;
            }
        }
        // Covers a task whose items were all already terminal.
        self.rollup_task_state(&task.id).await;
        Ok(())
    }

    /// Remove upload files no longer referenced by any incomplete task and
    /// older than [`UPLOAD_SWEEP_AGE`] (a shared upload directory may have one
    /// arriving at another instance). Runs at startup.
    fn sweep_uploads(&self, keep_tasks: &[Task]) {
        let dir = self.upload_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "upload sweep: cannot read dir");
                return;
            }
        };
        let keep: HashSet<PathBuf> = keep_tasks.iter().flat_map(upload_paths).collect();
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if keep.contains(&path) {
                continue;
            }
            if !entry.metadata().is_ok_and(|m| sweepable(&m)) {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "upload sweep: remove failed");
                }
            }
        }
        if removed > 0 {
            tracing::info!(removed, "swept orphaned upload files");
        }
    }

    /// Remember `task`'s uploads that are staged on this node, for
    /// [`Engine::sweep_own_uploads`].
    pub(crate) fn note_uploads(&self, task: &Task) {
        let mut known = self
            .inner
            .uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        known.extend(upload_paths(task).filter(|p| self.is_staged_upload(p)));
    }

    /// Remove the old uploads of this process's tasks ([`Engine::note_uploads`])
    /// that no unfinished task reads any more: those of a task deleted through
    /// another instance while it wasn't running here. Runs hourly. Unlike
    /// [`Engine::sweep_uploads`] it leaves every other file alone, so it can't
    /// remove the uploads of a server with another database that shares the
    /// directory.
    pub(crate) async fn sweep_own_uploads(&self) {
        let known: Vec<PathBuf> = {
            let known = self
                .inner
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            known.iter().cloned().collect()
        };
        let mut gone = Vec::new();
        let mut old = Vec::new();
        for path in known {
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if sweepable(&meta) => old.push(path),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => gone.push(path),
                Err(_) => {}
            }
        }
        {
            let mut known = self
                .inner
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for path in &gone {
                known.remove(path);
            }
        }
        if old.is_empty() {
            return;
        }
        // Read after the paths: a path is noted once its task is stored, so
        // any that is still needed is found here.
        let tasks = match self.inner.storage.load_incomplete_tasks().await {
            Ok(tasks) => tasks,
            Err(e) => {
                tracing::warn!(error = %e, "upload sweep: could not load the tasks");
                return;
            }
        };
        let keep: HashSet<PathBuf> = tasks.iter().flat_map(upload_paths).collect();
        old.retain(|p| !keep.contains(p));
        if !old.is_empty() {
            self.remove_uploads(old.iter().map(std::path::PathBuf::as_path));
            tracing::info!(removed = old.len(), "swept orphaned upload files");
        }
    }

    /// Drive one task to completion under the claim `run` holds: mark it
    /// processing, run every item concurrently (each bounded by the global
    /// semaphore), then mark it completed once all items are terminal.
    /// `reservations` holds one per item, in item order; each item gives its
    /// own back when it ends. Every write is fenced by the claim.
    pub(crate) async fn run_task(&self, task: Task, run: Running, reservations: Vec<Reservation>) {
        let task_id = task.id.clone();
        let uploads: Vec<PathBuf> = upload_paths(&task).collect();
        self.run_claimed(task, run, reservations).await;
        // A task deleted meanwhile (through any instance) leaves its upload
        // here, on the node its input is local to: the deleting instance
        // could only remove its own, and the tombstone no longer names it.
        // The run has ended, so nothing reads the file any more. (A run that
        // finished its task has removed it already.)
        if uploads.iter().any(|p| p.exists()) && self.deleted(&task_id).await {
            tracing::info!(task = %task_id, "task deleted; removing its upload");
            self.remove_uploads(uploads.iter().map(std::path::PathBuf::as_path));
        }
    }

    /// Whether task `id` is deleted: a tombstone, or gone. `false` when the
    /// database can't say.
    pub(crate) async fn deleted(&self, id: &str) -> bool {
        match self.inner.storage.get_task(id).await {
            Ok(Some(task)) => task.state == TaskState::Deleted,
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(task = %id, error = %e, "could not check whether the task was deleted");
                false
            }
        }
    }

    /// [`Engine::run_task`], once its uploads are noted.
    async fn run_claimed(&self, task: Task, run: Running, reservations: Vec<Reservation>) {
        let task_id = task.id.clone();
        let n_items = task.items.len();
        // The items run on the config in effect now, even if it is reloaded
        // while they run, and write only while the claim holds.
        let runner = self.running(&run);
        let cancel = run.ctl.cancel.clone();

        // Mark it processing, unless it has finished meanwhile or isn't ours
        // any more: then there is nothing left to run. One cancelled while we
        // still hold it (through another instance, or before this run
        // registered) still has its items finish, as cancelled.
        if !cancel.load(Ordering::SeqCst) {
            let started = self
                .inner
                .storage
                .set_task_state(&task_id, TaskState::Processing, runner.fence())
                .await;
            match started {
                Ok(true) => {}
                Ok(false) => match self.renew_one(&run.ctl).await {
                    Renewal::Held(TaskState::Cancelled) => cancel.store(true, Ordering::SeqCst),
                    renewal => {
                        tracing::info!(task = %task_id, "task already finished, or not this instance's; not running it");
                        // Perhaps still ours: hand it back (fenced by token).
                        if renewal != Renewal::Lost {
                            self.unrelease_later(&run.ctl);
                        }
                        // Dropping `reservations` gives every item's back.
                        return;
                    }
                },
                Err(e) => {
                    tracing::error!(task = %task_id, error = %e, "failed to mark task processing");
                    // Still ours: hand it back once the database answers.
                    self.unrelease_later(&run.ctl);
                    return;
                }
            }
        }

        let pinned = runner;
        let mut handles = Vec::with_capacity(n_items);
        debug_assert_eq!(reservations.len(), n_items);
        for ((idx, item), reservation) in task.items.into_iter().enumerate().zip(reservations) {
            let engine = pinned.clone();
            let tid = task_id.clone();
            let token = cancel.clone();
            handles.push(tokio::spawn(async move {
                engine.run_item(tid, idx, item, token, reservation).await;
            }));
        }
        for h in handles {
            if let Err(e) = h.await {
                tracing::error!(task = %task_id, error = %e, "item task panicked");
            }
        }

        // Reflect the items: a backstop in case an item task panicked before it
        // could roll up, and the point where a cancelled task's uploads are
        // removed. (A cancel wrote the task's state before signalling.) A run
        // that lost its claim writes nothing.
        pinned.rollup_task_state(&task_id).await;
        drop(run);
    }

    /// Start the hourly maintenance loop: purge finished tasks older than
    /// `database.retention` (when set) and result-cache entries older than
    /// `cache.ttl_secs` (when the cache is enabled with a TTL), and sweep this
    /// process's orphaned uploads. The settings are read from the current config on every
    /// pass, so a reload applies to the next one.
    pub(crate) fn spawn_maintenance(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            let mut first = true;
            loop {
                tick.tick().await;
                let config = engine.config();
                let retention = config.database.retention.as_deref().and_then(|spec| {
                    let window = apollo_storage::retention::parse(spec);
                    if window.is_none() {
                        tracing::warn!(retention = %spec, "could not parse retention window; skipped");
                    }
                    window.map(|w| w.as_secs())
                });
                let cache_ttl = config
                    .cache
                    .as_ref()
                    .filter(|c| c.enabled)
                    .and_then(|c| c.ttl_secs);
                let now = now_unix();
                if let Some(secs) = retention {
                    let cutoff = cutoff_before(now, secs);
                    match engine.inner.storage.purge_finished_before(cutoff).await {
                        Ok(n) if n > 0 => tracing::info!(removed = n, "retention purge"),
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "retention purge failed"),
                    }
                }
                if let Some(ttl) = cache_ttl {
                    match engine
                        .inner
                        .storage
                        .purge_cache_before(cutoff_before(now, ttl))
                        .await
                    {
                        Ok(n) if n > 0 => tracing::info!(removed = n, "cache purge"),
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "cache purge failed"),
                    }
                }
                // The first pass is right at startup, where `recover` sweeps.
                if first {
                    first = false;
                    continue;
                }
                engine.sweep_own_uploads().await;
            }
        });
    }
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// The unix time `age_secs` before `now`. An age too long for an `i64`
/// (`u64::MAX` meaning "forever") lands far in the past instead of wrapping
/// into the future.
pub(crate) fn cutoff_before(now: i64, age_secs: u64) -> i64 {
    now.saturating_sub(i64::try_from(age_secs).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::cutoff_before;

    #[test]
    fn a_cutoff_lies_the_age_before_now() {
        assert_eq!(cutoff_before(1_000_000, 0), 1_000_000);
        assert_eq!(cutoff_before(1_000_000, 3_600), 996_400);
    }

    #[test]
    fn an_age_of_u64_max_puts_the_cutoff_in_the_past_not_the_future() {
        let now = 1_800_000_000;
        assert_eq!(cutoff_before(now, u64::MAX), now - i64::MAX);
        assert!(cutoff_before(now, u64::MAX) < now);
    }

    #[test]
    fn an_age_just_past_i64_max_is_clamped_like_i64_max() {
        let now = 1_800_000_000;
        let first_too_long = i64::MAX.unsigned_abs() + 1;
        assert_eq!(
            cutoff_before(now, first_too_long),
            cutoff_before(now, i64::MAX.unsigned_abs())
        );
    }

    #[test]
    fn a_cutoff_before_a_negative_now_saturates_instead_of_overflowing() {
        assert_eq!(cutoff_before(-10, u64::MAX), i64::MIN);
    }
}
