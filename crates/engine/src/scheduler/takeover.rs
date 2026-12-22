//! Taking over the tasks of instances that stopped: which claims a pass may
//! take, whether this node has been in touch with the database long enough
//! to trust a lease it finds lapsed, and the tasks a takeover can only fail.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use apollo_domain::task::Task;
use apollo_domain::{ErrorKind, Input, TaskError};
use apollo_storage::dto::{Claimable, TaskCursor};
use apollo_storage::{ClaimMode, StorageError};

use super::{Contact, Registered, Scheduler};
use crate::error::EngineError;
use crate::runner::RunEnd;

/// Claims a task may take after crashes before it is failed as poison: the
/// claim that counts one more attempt fails it.
pub(crate) const MAX_RESUME_ATTEMPTS: u32 = 3;

/// How long a task this node can't run is left out of its passes, in lease
/// periods.
const UNRUNNABLE_LEASES: u32 = 10;

/// What the takeover passes keep between passes.
#[derive(Default)]
pub(super) struct Takeover {
    /// Held through a pass, so two never run at once, and a hand-back of
    /// every claim waits for the one going on.
    pub(super) pass: tokio::sync::Mutex<()>,
    /// Tasks this node can't run (a model of theirs it lacks), and when that
    /// was found.
    unrunnable: Mutex<HashMap<String, Instant>>,
    /// Whether this node is in touch with the database, shared with the
    /// outbox delivery.
    contact: Arc<Contact>,
}

impl Takeover {
    fn unrunnable(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.unrunnable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Scheduler {
    /// Runs a claim pass every [`Scheduler::renew_every`], taking over the
    /// tasks of instances that stopped (a shared database): every one this
    /// node may take while it takes work over, its own pinned ones while it
    /// is drained by hand. While it drains or stops it takes nothing, but
    /// keeps reading, so its contact with the database stays current. Ends
    /// once the scheduler stops (see [`Scheduler::hand_back_within`]).
    pub(crate) fn spawn_takeover(&self) -> tokio::task::JoinHandle<()> {
        let scheduler = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(scheduler.renew_every());
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tick.tick().await;
                if scheduler.closing() {
                    return;
                }
                if scheduler.scope().is_none() {
                    scheduler.keep_in_touch().await;
                    continue;
                }
                if let Err(e) = scheduler.claim_pass().await {
                    tracing::warn!(error = %e, "could not look for tasks to take over");
                }
            }
        })
    }

    /// The claims a pass may take: every unfinished task on a database only
    /// this process uses; on a shared one those nobody holds, and also those
    /// whose lease lapsed once this node has been in touch with the database
    /// for a whole lease (a lease that lapsed while the database was out of
    /// reach for everyone hasn't lapsed for want of its holder).
    pub(super) fn claim_mode(&self) -> ClaimMode {
        if !self.shared.store.shared() {
            ClaimMode::Force
        } else if self.settled() {
            ClaimMode::Expired
        } else {
            ClaimMode::Open
        }
    }

    /// Notes whether the database answered a read or write of the claims.
    pub(crate) fn connected(&self, ok: bool) {
        self.shared.takeover.contact.connected(ok);
    }

    /// Whether this node has been in touch with the database for a whole
    /// lease.
    pub(crate) fn settled(&self) -> bool {
        self.shared.takeover.contact.settled(self.shared.lease_ttl)
    }

    /// This node's contact record, for the outbox delivery to share.
    pub(crate) fn contact(&self) -> Arc<Contact> {
        Arc::clone(&self.shared.takeover.contact)
    }

    /// Counts this node as in touch with the database since `since`.
    #[cfg(test)]
    pub(super) fn connected_since(&self, since: Instant) {
        self.shared.takeover.contact.connected_since(since);
    }

    /// Reads a page of candidates for a pass in `mode`, after `after`,
    /// leaving out `skip`. On a shared database the read waits a lease at
    /// most; one that fails or times out leaves this node unsettled.
    pub(super) async fn candidates(
        &self, mode: ClaimMode, skip: &[String], after: Option<&TaskCursor>, limit: usize,
    ) -> Result<Vec<Claimable>, EngineError> {
        let shared = &self.shared;
        let read =
            shared
                .store
                .claimable_tasks(mode, &shared.node, skip, self.pin_grace(), after, limit);
        let read = if mode == ClaimMode::Force {
            read.await
        } else {
            let limit = shared.lease_ttl;
            tokio::time::timeout(limit, read)
                .await
                .unwrap_or(Err(StorageError::Timeout(limit)))
        };
        self.connected(read.is_ok());
        Ok(read?)
    }

    /// The tasks this node found it can't run, not long ago: a pass leaves
    /// them out. Forgets those found longer ago.
    pub(super) fn unrunnable_tasks(&self) -> Vec<String> {
        let forget_after = self.shared.lease_ttl * UNRUNNABLE_LEASES;
        let mut unrunnable = self.shared.takeover.unrunnable();
        unrunnable.retain(|_, at| at.elapsed() < forget_after);
        unrunnable.keys().cloned().collect()
    }

    /// This node can't run `task_id`: its passes leave it out for a while,
    /// for an instance that can.
    pub(super) fn leave_unrunnable(&self, task_id: &str) {
        self.shared
            .takeover
            .unrunnable()
            .insert(task_id.to_string(), Instant::now());
    }

    /// Why a takeover of `task`, just claimed with its `attempts`, fails it
    /// instead of running it: its input is local to a node that is gone
    /// (`abandoned_pin`), no instance that looked has the model `unrunnable`,
    /// or it crashed its holders too often. `None`: it runs.
    pub(super) async fn takeover_failure(
        &self, task: &Task, abandoned_pin: Option<&str>, unrunnable: Option<&str>, attempts: u32,
    ) -> Option<TaskError> {
        if let Some(node) = abandoned_pin {
            let input = self.shared.store.task_input(&task.id).await;
            let what = match input {
                Ok(Some(input)) if matches!(input.input, Input::Bytes { .. }) => "was uploaded to",
                Ok(Some(_)) => "is a local file on",
                _ => "is local to",
            };
            return Some(TaskError::fetch(format!(
                "the input {what} node {node}, which stopped before finishing the task; submit it again"
            )));
        }
        if let Some(model) = unrunnable {
            return Some(TaskError::new(
                ErrorKind::ModelUnavailable,
                format!(
                    "no instance sharing the database can run the task: model `{model}` is not configured on this one"
                ),
            ));
        }
        (attempts > MAX_RESUME_ATTEMPTS).then(|| {
            TaskError::internal(format!(
                "task interrupted by {MAX_RESUME_ATTEMPTS} crashes; giving up"
            ))
        })
    }

    /// Fails `task`, taken over under `registered`'s claim, with `error`,
    /// without running it.
    pub(super) async fn fail_taken(&self, registered: &Registered, task: &Task, error: TaskError) {
        tracing::warn!(task = %task.id, error = %error.message, "failing a task taken over");
        self.finish_run(registered, task, RunEnd::Failed(error))
            .await;
    }

    /// How long a pass that read slowly waits before it reads again (see
    /// [`Scheduler::claim_pass`]).
    pub(super) fn look_again_after(&self) -> Duration {
        self.shared.lease_ttl / 2
    }
}
