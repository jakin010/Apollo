//! [`Stalled`] and its [`StallGate`]: the new [`Storage`] that waits while
//! the database is unreachable, or fails chosen calls.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::judgement::Judgement;
use apollo_domain::model::ModelName;
use apollo_domain::privacy::{KeyedHash, SecretId};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::JudgeName;
use apollo_domain::task::Task;
use apollo_domain::value::{Sample, Value};
use apollo_domain::{BlockedHash, BlocklistChange, ListHeader, Revocation, TaskState};
use apollo_storage::dto::{
    CancelAsked, Claim, ClaimQuery, Claimable, DeletedTask, EndReason, Finish, Finished, Found,
    FoundCursor, FreeEnd, Freed, Held, HeldClaim, LapsedTask, LineQuery, LineView, ListVersion,
    NewJudge, NewTask, Node, OverdueTask, OwnerScope, PendingEvent, Renewal, Renewed, RequestMatch,
    SeenNode, SharedKey, SourceHead, SourceStep, TaskInput, TaskPage, TaskQuery, TaskRef, TiedTask,
    Update, WaitingCount, WaitingKind, WaitingTask,
};
use apollo_storage::store::{
    AuthStore, BlocklistStore, CacheStore, JudgementStore, LeaseStore, LineStore, NodeStore,
    OutboxStore, ResultStore, RevisionStore, SampleStore, Storage, SubjectSecretStore,
    SubjectStore, TaskInputStore, TaskRefStore, TaskStore,
};
use apollo_storage::{ClaimMode, Delivery, Fence, Lease, StorageError, TaskLease};

/// A store whose every call waits while its [`StallGate`] is shut, as when the
/// database is unreachable, and goes through once it opens. Everything goes to
/// `inner`.
pub struct Stalled {
    pub inner: Arc<dyn Storage>,
    gate: Arc<Gate>,
    /// Reported as one that several mains use, whatever `inner` is.
    several_mains: bool,
}

/// What a [`Stalled`] store and its [`StallGate`] share.
struct Gate {
    open: tokio::sync::watch::Sender<bool>,
    /// Every call so far, as a line (see [`StallGate::lines`]).
    lines: std::sync::Mutex<Vec<String>>,
    /// See [`StallGate::land_late`].
    late: std::sync::atomic::AtomicBool,
    /// What every `waiting` asked for.
    looks: std::sync::Mutex<Vec<LineQuery>>,
    /// Shut the gate once this call has run, holding its answer or not (see
    /// [`StallGate::shut_after`]).
    shut_after: std::sync::Mutex<Option<(&'static str, bool)>>,
    /// Calls of these names wait, whether the gate is open or not (see
    /// [`StallGate::hold_call`]).
    held_calls: tokio::sync::watch::Sender<Vec<&'static str>>,
    /// Calls of this name (for this model, if one is named) that go through,
    /// then calls that fail (see [`StallGate::fail_call`]).
    /// At most one for each call.
    failing: std::sync::Mutex<Vec<Failing>>,
}

/// Which calls a [`Stalled`] store fails (see [`StallGate::fail_call`]).
struct Failing {
    call: &'static str,
    /// Only `write_batch` calls holding a result of this model, when set.
    model: Option<&'static str>,
    pass: usize,
    fail: usize,
}

/// Shuts and opens a [`Stalled`] store (open to begin with), and counts the
/// calls that reached it.
pub struct StallGate(Arc<Gate>);

impl StallGate {
    pub fn shut(&self) {
        self.0.open.send_replace(false);
    }
    pub fn open(&self) {
        self.0.open.send_replace(true);
    }
    /// Whether it is shut, by [`StallGate::shut`] or [`StallGate::shut_after`].
    pub fn is_shut(&self) -> bool {
        !*self.0.open.borrow()
    }
    /// Calls made to the store so far (`several_mains` aside), waiting or not.
    pub fn calls(&self) -> usize {
        self.0.lines.lock().unwrap().len()
    }
    /// The calls counted by [`StallGate::calls`], in order: each the name of
    /// its [`Storage`] method, a `write_batch` with the state it gives each
    /// step (`write_batch vit=done`).
    pub fn lines(&self) -> Vec<String> {
        self.0.lines.lock().unwrap().clone()
    }
    /// What each look at the line asked for since the last time this was asked,
    /// in order.
    pub fn take_looks(&self) -> Vec<LineQuery> {
        std::mem::take(&mut *self.0.looks.lock().unwrap())
    }
    /// Shut the gate as soon as the next `call` (a [`Storage`] method, by
    /// name, such as `"claim_task"`) has run on `inner`: the calls after it
    /// wait. With `hold_answer` its own answer waits too, as when a write
    /// lands but its answer is late.
    pub fn shut_after(&self, call: &'static str, hold_answer: bool) {
        *self.0.shut_after.lock().unwrap() = Some((call, hold_answer));
    }
    /// Hold every `call` (a [`Storage`] method, by name) until
    /// [`StallGate::release_call`], while other calls go through. A call
    /// held before goes through now.
    pub fn hold_call(&self, call: &'static str) {
        self.0.held_calls.send_replace(vec![call]);
    }
    /// [`StallGate::hold_call`], keeping the calls held before held.
    pub fn hold_also(&self, call: &'static str) {
        self.0.held_calls.send_modify(|held| {
            if !held.contains(&call) {
                held.push(call);
            }
        });
    }
    /// A held `take` lands once it is let through, also when its caller gave up
    /// waiting for it, as one on its way to the database does.
    pub fn land_late(&self) {
        self.0.late.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    /// Lets every held call through.
    pub fn release_call(&self) {
        self.0.held_calls.send_replace(Vec::new());
    }
    /// Lets the held `call` through; other held calls still wait.
    pub fn release_only(&self, call: &'static str) {
        self.0
            .held_calls
            .send_modify(|held| held.retain(|h| *h != call));
    }
    /// Let the next `pass` calls of `call` (`write_batch`, `load_samples`,
    /// `cache_lookup_many`, `passthrough`, `revision`, `results`, `waiting`,
    /// `take`, `free`, `renew`, `position`, `uploads_of`, `unfinished_uploads`, `nodes` or
    /// `put_node`) through, then fail the `fail` after them, as when the database drops the connection.
    pub fn fail_call(&self, call: &'static str, pass: usize, fail: usize) {
        self.fail(Failing {
            call,
            model: None,
            pass,
            fail,
        });
    }
    fn fail(&self, failing: Failing) {
        let mut all = self.0.failing.lock().unwrap();
        all.retain(|other| other.call != failing.call);
        all.push(failing);
    }
    /// [`StallGate::fail_call`] for the `write_batch` calls holding a result
    /// of `model` only; batches of other models' results are stored.
    pub fn fail_results_of(&self, model: &'static str, pass: usize, fail: usize) {
        self.fail(Failing {
            call: "write_batch",
            model: Some(model),
            pass,
            fail,
        });
    }
}

impl Drop for StallGate {
    /// A dropped gate leaves the store as it was: calls go through.
    fn drop(&mut self) {
        self.0.shut_after.lock().unwrap().take();
        self.0.held_calls.send_replace(Vec::new());
        self.0.open.send_replace(true);
    }
}

impl Gate {
    /// Whether the call `name` fails, one more of it gone.
    fn fails(&self, name: &str, models: &[&str]) -> bool {
        let mut failing = self.failing.lock().unwrap();
        match failing.iter_mut().find(|f| f.call == name) {
            Some(f) if f.model.is_some_and(|m| !models.contains(&m)) => false,
            Some(f) if f.pass > 0 => {
                f.pass -= 1;
                false
            }
            Some(f) if f.fail > 0 => {
                f.fail -= 1;
                true
            }
            _ => false,
        }
    }
}

impl Stalled {
    pub fn new(inner: Arc<dyn Storage>) -> (Self, StallGate) {
        let (open, _) = tokio::sync::watch::channel(true);
        let gate = Arc::new(Gate {
            open,
            lines: std::sync::Mutex::default(),
            late: std::sync::atomic::AtomicBool::new(false),
            looks: std::sync::Mutex::default(),
            shut_after: std::sync::Mutex::new(None),
            held_calls: tokio::sync::watch::channel(Vec::new()).0,
            failing: std::sync::Mutex::default(),
        });
        let stalled = Self {
            inner,
            gate: Arc::clone(&gate),
            several_mains: false,
        };
        (stalled, StallGate(gate))
    }

    /// [`Stalled::new`], reported as a database of several mains (so an engine on it
    /// renews its leases), whatever `inner` is.
    pub fn new_shared(inner: Arc<dyn Storage>) -> (Self, StallGate) {
        let (stalled, gate) = Self::new(inner);
        let stalled = Self {
            several_mains: true,
            ..stalled
        };
        (stalled, gate)
    }

    async fn until_open(&self) {
        let mut open = self.gate.open.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }

    /// `call`, the method `name`, once the gate is open.
    async fn call<T>(&self, name: &'static str, call: impl std::future::Future<Output = T>) -> T {
        self.record(name);
        self.answer(name, call).await
    }

    fn record(&self, line: impl Into<String>) {
        self.gate.lines.lock().unwrap().push(line.into());
    }

    /// [`Stalled::call`], recorded already.
    async fn answer<T>(&self, name: &'static str, call: impl std::future::Future<Output = T>) -> T {
        let mut held = self.gate.held_calls.subscribe();
        let _ = held.wait_for(|held| !held.contains(&name)).await;
        self.until_open().await;
        let answer = call.await;
        let hook = {
            let mut hook = self.gate.shut_after.lock().unwrap();
            if hook.is_some_and(|(call, _)| call == name) {
                hook.take()
            } else {
                None
            }
        };
        if let Some((_, hold_answer)) = hook {
            self.gate.open.send_replace(false);
            if hold_answer {
                self.until_open().await;
            }
        }
        answer
    }

    /// [`Stalled::call`], or an error when [`StallGate::fail_call`] says so.
    /// It is recorded as `line`; `models` are the models whose results it
    /// stores, if any.
    async fn failable<T>(
        &self, name: &'static str, line: &str, models: &[&str],
        call: impl std::future::Future<Output = Result<T, StorageError>>,
    ) -> Result<T, StorageError> {
        self.record(line);
        if self.gate.fails(name, models) {
            return Err(StorageError::Surreal("Connection reset".into()));
        }
        self.answer(name, call).await
    }
}

#[async_trait::async_trait]
impl TaskStore for Stalled {
    async fn create_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, lease: Option<&Lease<'_>>,
        pin: Option<&str>,
    ) -> Result<(), StorageError> {
        self.call(
            "create_task",
            self.inner.create_task(task, input, judge, lease, pin),
        )
        .await
    }
    async fn store_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, new: &NewTask,
        lease: Option<&TaskLease<'_>>,
    ) -> Result<Duration, StorageError> {
        self.call(
            "store_task",
            self.inner.store_task(task, input, judge, new, lease),
        )
        .await
    }
    async fn get_task(&self, id: &str) -> Result<Option<Task>, StorageError> {
        self.call("get_task", self.inner.get_task(id)).await
    }
    async fn task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<RequestMatch>, StorageError> {
        self.call(
            "task_by_request",
            self.inner.task_by_request(owner, request_id),
        )
        .await
    }
    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, StorageError> {
        self.call("list_tasks", self.inner.list_tasks(query)).await
    }
    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>, StorageError> {
        self.call("count_tasks_by_state", self.inner.count_tasks_by_state())
            .await
    }
    async fn set_task_state(
        &self, id: &str, state: TaskState, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.call(
            "set_task_state",
            self.inner.set_task_state(id, state, fence),
        )
        .await
    }
    async fn request_cancel(&self, id: &str) -> Result<CancelAsked, StorageError> {
        self.call("request_cancel", self.inner.request_cancel(id))
            .await
    }
    async fn finish_task(
        &self, id: &str, fence: Fence<'_>, delivery: Delivery<'_>, finish: &Finish,
    ) -> Result<Finished, StorageError> {
        self.call(
            "finish_task",
            self.inner.finish_task(id, fence, delivery, finish),
        )
        .await
    }
    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>, StorageError> {
        self.call("delete_task", self.inner.delete_task(id)).await
    }
    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64, StorageError> {
        self.call(
            "purge_finished_before",
            self.inner.purge_finished_before(cutoff_unix_secs),
        )
        .await
    }
}

#[async_trait::async_trait]
impl TaskInputStore for Stalled {
    async fn task_input(&self, task_id: &str) -> Result<Option<TaskInput>, StorageError> {
        self.call("task_input", self.inner.task_input(task_id))
            .await
    }
    async fn passthrough(
        &self, task_id: &str,
    ) -> Result<Option<BTreeMap<String, String>>, StorageError> {
        self.failable(
            "passthrough",
            "passthrough",
            &[],
            self.inner.passthrough(task_id),
        )
        .await
    }
}

#[async_trait::async_trait]
impl TaskRefStore for Stalled {
    async fn task_refs(&self, task_id: &str) -> Result<Vec<TaskRef>, StorageError> {
        self.call("task_refs", self.inner.task_refs(task_id)).await
    }
    async fn source_ids(
        &self, task_id: &str, scope: &OwnerScope,
    ) -> Result<Vec<String>, StorageError> {
        self.call("source_ids", self.inner.source_ids(task_id, scope))
            .await
    }
    async fn source_heads(&self, ids: &[String]) -> Result<Vec<SourceHead>, StorageError> {
        self.call("source_heads", self.inner.source_heads(ids))
            .await
    }
    async fn source_results(
        &self, ids: &[String], models: &[ModelName],
    ) -> Result<BTreeMap<String, Vec<SourceStep>>, StorageError> {
        self.call("source_results", self.inner.source_results(ids, models))
            .await
    }
}

#[async_trait::async_trait]
impl JudgementStore for Stalled {
    async fn judgement(&self, task_id: &str) -> Result<Option<Judgement>, StorageError> {
        self.call("judgement", self.inner.judgement(task_id)).await
    }
    async fn judgements(
        &self, task_ids: &[String],
    ) -> Result<BTreeMap<String, Judgement>, StorageError> {
        self.call("judgements", self.inner.judgements(task_ids))
            .await
    }
}

#[async_trait::async_trait]
impl SubjectStore for Stalled {
    async fn fence_subject(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>, StorageError> {
        self.call(
            "fence_subject",
            self.inner.fence_subject(hash, judge, scope),
        )
        .await
    }
    async fn subject_tasks(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>, StorageError> {
        self.call(
            "subject_tasks",
            self.inner.subject_tasks(hash, judge, scope),
        )
        .await
    }
    async fn tasks_under_other_secrets(
        &self, secret_id: &SecretId, scope: &OwnerScope,
    ) -> Result<u64, StorageError> {
        self.call(
            "tasks_under_other_secrets",
            self.inner.tasks_under_other_secrets(secret_id, scope),
        )
        .await
    }
}

#[async_trait::async_trait]
impl SubjectSecretStore for Stalled {
    async fn secret_id(&self) -> Result<Option<SecretId>, StorageError> {
        self.call("secret_id", self.inner.secret_id()).await
    }
    async fn publish_secret_id(&self, id: &SecretId, node: &str) -> Result<SecretId, StorageError> {
        self.call("publish_secret_id", self.inner.publish_secret_id(id, node))
            .await
    }
    async fn replace_secret_id(&self, id: &SecretId, node: &str) -> Result<(), StorageError> {
        self.call("replace_secret_id", self.inner.replace_secret_id(id, node))
            .await
    }
}

#[async_trait::async_trait]
impl RevisionStore for Stalled {
    async fn put_revision(&self, hash: &str, plan: &[u8]) -> Result<(), StorageError> {
        self.call("put_revision", self.inner.put_revision(hash, plan))
            .await
    }
    async fn revision(&self, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.failable("revision", "revision", &[], self.inner.revision(hash))
            .await
    }
}

#[async_trait::async_trait]
impl ResultStore for Stalled {
    async fn write_batch(
        &self, task_id: &str, fence: Fence<'_>, updates: &[(Slot, Update)],
    ) -> Result<bool, StorageError> {
        let models: Vec<&str> = updates.iter().map(|(_, u)| u.model.as_str()).collect();
        let states: Vec<String> = updates
            .iter()
            .map(|(Slot::Unit { step, .. }, u)| format!("{step}={}", u.state.as_str()))
            .collect();
        self.failable(
            "write_batch",
            &format!("write_batch {}", states.join(" ")),
            &models,
            self.inner.write_batch(task_id, fence, updates),
        )
        .await
    }
    async fn clear_results(
        &self, task_id: &str, fence: Fence<'_>, units: &[Unit],
    ) -> Result<bool, StorageError> {
        self.call(
            "clear_results",
            self.inner.clear_results(task_id, fence, units),
        )
        .await
    }
    async fn results(&self, task_id: &str) -> Result<Vec<(Slot, Update)>, StorageError> {
        self.failable("results", "results", &[], self.inner.results(task_id))
            .await
    }
}

#[async_trait::async_trait]
impl SampleStore for Stalled {
    async fn append_samples(
        &self, task_id: &str, slot: &Slot, mr1: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.call(
            "append_samples",
            self.inner
                .append_samples(task_id, slot, mr1, samples, fence),
        )
        .await
    }
    async fn load_samples(
        &self, task_id: &str, slot: &Slot,
    ) -> Result<Vec<(Sample, Option<String>)>, StorageError> {
        self.failable(
            "load_samples",
            "load_samples",
            &[],
            self.inner.load_samples(task_id, slot),
        )
        .await
    }
}

#[async_trait::async_trait]
impl LeaseStore for Stalled {
    fn several_mains(&self) -> bool {
        self.several_mains || self.inner.several_mains()
    }
    async fn claimable_tasks(&self, query: &ClaimQuery) -> Result<Vec<Claimable>, StorageError> {
        self.call("claimable_tasks", self.inner.claimable_tasks(query))
            .await
    }
    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<Claim>, StorageError> {
        self.call("claim_task", self.inner.claim_task(id, lease, mode, grace))
            .await
    }
    async fn renew_claims(
        &self, held: &[Held], ttl: Duration,
    ) -> Result<Vec<Renewal>, StorageError> {
        self.call("renew_claims", self.inner.renew_claims(held, ttl))
            .await
    }
    async fn release_claims(&self, held: &[Held]) -> Result<u64, StorageError> {
        self.call("release_claims", self.inner.release_claims(held))
            .await
    }
}

#[async_trait::async_trait]
impl LineStore for Stalled {
    async fn waiting(&self, query: &LineQuery) -> Result<LineView, StorageError> {
        self.gate.looks.lock().unwrap().push(query.clone());
        self.failable("waiting", "waiting", &[], self.inner.waiting(query))
            .await
    }
    async fn still_waiting(
        &self, tasks: &[(String, i64)],
    ) -> Result<Vec<(String, i64)>, StorageError> {
        self.call("still_waiting", self.inner.still_waiting(tasks))
            .await
    }
    async fn take(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, started: bool,
    ) -> Result<Option<Claim>, StorageError> {
        if self.gate.late.load(std::sync::atomic::Ordering::SeqCst) {
            self.record("take");
            let mut held = self.gate.held_calls.subscribe();
            let inner = Arc::clone(&self.inner);
            let (task, token) = (task.clone(), lease.token.to_string());
            let (holder, ttl) = (lease.holder.clone(), lease.ttl);
            let take = tokio::spawn(async move {
                let _ = held.wait_for(|held| !held.contains(&"take")).await;
                let lease = TaskLease {
                    token: &token,
                    holder: &holder,
                    ttl,
                };
                inner.take(&task, &lease, started).await
            });
            return take.await.expect("the take");
        }
        self.failable("take", "take", &[], self.inner.take(task, lease, started))
            .await
    }
    async fn take_to_end(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, reason: EndReason,
    ) -> Result<Option<Claim>, StorageError> {
        self.call("take_to_end", self.inner.take_to_end(task, lease, reason))
            .await
    }
    async fn renew(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewed>, StorageError> {
        self.failable("renew", "renew", &[], self.inner.renew(held, ttl))
            .await
    }
    async fn start(&self, id: &str, token: &str) -> Result<bool, StorageError> {
        self.call("start", self.inner.start(id, token)).await
    }
    async fn free(&self, id: &str, token: &str, freed: &Freed) -> Result<FreeEnd, StorageError> {
        self.failable("free", "free", &[], self.inner.free(id, token, freed))
            .await
    }
    async fn move_claim(
        &self, id: &str, token: &str, lease: &TaskLease<'_>,
    ) -> Result<bool, StorageError> {
        self.call("move_claim", self.inner.move_claim(id, token, lease))
            .await
    }
    async fn lapsed(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<LapsedTask>, StorageError> {
        self.call("lapsed", self.inner.lapsed(after, limit)).await
    }
    async fn overdue(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<OverdueTask>, StorageError> {
        self.call("overdue", self.inner.overdue(after, limit)).await
    }
    async fn cancelled_waiting(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>, StorageError> {
        self.call(
            "cancelled_waiting",
            self.inner.cancelled_waiting(after, limit),
        )
        .await
    }
    async fn waiting_kinds(&self) -> Result<Vec<WaitingKind>, StorageError> {
        self.call("waiting_kinds", self.inner.waiting_kinds()).await
    }
    async fn waiting_of(
        &self, revision: &str, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>, StorageError> {
        self.call("waiting_of", self.inner.waiting_of(revision, after, limit))
            .await
    }
    async fn tied_to_gone(
        &self, alive: &[String], after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<TiedTask>, StorageError> {
        self.call("tied_to_gone", self.inner.tied_to_gone(alive, after, limit))
            .await
    }
    async fn held_by_mains(&self) -> Result<Vec<HeldClaim>, StorageError> {
        self.call("held_by_mains", self.inner.held_by_mains()).await
    }
    async fn retie_all(&self, name: &str) -> Result<u64, StorageError> {
        self.call("retie_all", self.inner.retie_all(name)).await
    }
    async fn waiting_counts(&self, limit: u32) -> Result<Vec<WaitingCount>, StorageError> {
        self.call("waiting_counts", self.inner.waiting_counts(limit))
            .await
    }
    async fn unfinished_of(&self, judge: &JudgeName, limit: u32) -> Result<u32, StorageError> {
        self.call("unfinished_of", self.inner.unfinished_of(judge, limit))
            .await
    }
    async fn waiting_of_judge(&self, judge: &JudgeName, limit: u32) -> Result<u32, StorageError> {
        self.call(
            "waiting_of_judge",
            self.inner.waiting_of_judge(judge, limit),
        )
        .await
    }
    async fn held_by(&self, name: &str) -> Result<u32, StorageError> {
        self.call("held_by", self.inner.held_by(name)).await
    }
    async fn claims_of(&self, name: &str) -> Result<Vec<HeldClaim>, StorageError> {
        self.call("claims_of", self.inner.claims_of(name)).await
    }
    async fn position(&self, id: &str) -> Result<u32, StorageError> {
        self.failable("position", "position", &[], self.inner.position(id))
            .await
    }
    async fn uploads_of(&self, name: &str) -> Result<Vec<PathBuf>, StorageError> {
        self.failable("uploads_of", "uploads_of", &[], self.inner.uploads_of(name))
            .await
    }
    async fn unfinished_uploads(&self) -> Result<Vec<PathBuf>, StorageError> {
        self.failable(
            "unfinished_uploads",
            "unfinished_uploads",
            &[],
            self.inner.unfinished_uploads(),
        )
        .await
    }
}

#[async_trait::async_trait]
impl NodeStore for Stalled {
    async fn put_node(&self, node: &Node) -> Result<bool, StorageError> {
        self.failable("put_node", "put_node", &[], self.inner.put_node(node))
            .await
    }
    async fn join_node(&self, node: &Node) -> Result<(), StorageError> {
        self.call("join_node", self.inner.join_node(node)).await
    }
    async fn stop_node(&self, name: &str, process: &str) -> Result<bool, StorageError> {
        self.call("stop_node", self.inner.stop_node(name, process))
            .await
    }
    async fn nodes(&self) -> Result<Vec<SeenNode>, StorageError> {
        self.failable("nodes", "nodes", &[], self.inner.nodes())
            .await
    }
    async fn check_form(&self) -> Result<(), StorageError> {
        self.call("check_form", self.inner.check_form()).await
    }
    async fn remove_old_nodes(&self) -> Result<u64, StorageError> {
        self.call("remove_old_nodes", self.inner.remove_old_nodes())
            .await
    }
}

#[async_trait::async_trait]
impl OutboxStore for Stalled {
    async fn pending_events(&self) -> Result<Vec<PendingEvent>, StorageError> {
        self.call("pending_events", self.inner.pending_events())
            .await
    }
    async fn count_pending_events(&self) -> Result<u64, StorageError> {
        self.call("count_pending_events", self.inner.count_pending_events())
            .await
    }
    async fn claim_pending_events(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingEvent>, StorageError> {
        self.call(
            "claim_pending_events",
            self.inner
                .claim_pending_events(holder, target, mode, ttl, limit),
        )
        .await
    }
    async fn renew_event_claims(
        &self, holder: &str, events: &[PendingEvent], ttl: Duration,
    ) -> Result<Vec<bool>, StorageError> {
        self.call(
            "renew_event_claims",
            self.inner.renew_event_claims(holder, events, ttl),
        )
        .await
    }
    async fn release_event_claim(&self, task_id: &str, holder: &str) -> Result<bool, StorageError> {
        self.call(
            "release_event_claim",
            self.inner.release_event_claim(task_id, holder),
        )
        .await
    }
    async fn mark_event_delivered(
        &self, task_id: &str, holder: &str,
    ) -> Result<bool, StorageError> {
        self.call(
            "mark_event_delivered",
            self.inner.mark_event_delivered(task_id, holder),
        )
        .await
    }
}

#[async_trait::async_trait]
impl CacheStore for Stalled {
    async fn cache_lookup(
        &self, content_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<Value>, StorageError> {
        self.call(
            "cache_lookup",
            self.inner
                .cache_lookup(content_hash, model, sr1, fresh_after),
        )
        .await
    }
    async fn cache_lookup_many(
        &self, content_hashes: &[String], model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<BTreeMap<String, Value>, StorageError> {
        self.failable(
            "cache_lookup_many",
            "cache_lookup_many",
            &[model],
            self.inner
                .cache_lookup_many(content_hashes, model, sr1, fresh_after),
        )
        .await
    }
    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, sr1: &str, output: &Value,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.call(
            "cache_store",
            self.inner
                .cache_store(task_id, content_hash, model, sr1, output, fence),
        )
        .await
    }
    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<String>, StorageError> {
        self.call(
            "url_cache_lookup",
            self.inner
                .url_cache_lookup(url_hash, model, sr1, fresh_after),
        )
        .await
    }
    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, sr1: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.call(
            "url_cache_store",
            self.inner
                .url_cache_store(task_id, url_hash, model, sr1, content_hash, fence),
        )
        .await
    }
    async fn purge_cache_before(&self, cutoff: i64) -> Result<u64, StorageError> {
        self.call("purge_cache_before", self.inner.purge_cache_before(cutoff))
            .await
    }
}

#[async_trait::async_trait]
impl BlocklistStore for Stalled {
    async fn blocklist_create(&self, list: &str) -> Result<ListHeader, StorageError> {
        self.call("blocklist_create", self.inner.blocklist_create(list))
            .await
    }
    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>, StorageError> {
        self.call("blocklist_header", self.inner.blocklist_header(list))
            .await
    }
    async fn blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion, StorageError> {
        self.call(
            "blocklist_apply",
            self.inner.blocklist_apply(list, adds, removes, actor),
        )
        .await
    }
    async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(ListVersion, Vec<String>), StorageError> {
        self.call(
            "blocklist_remove_reference",
            self.inner
                .blocklist_remove_reference(list, reference, actor),
        )
        .await
    }
    async fn blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>, StorageError> {
        self.call(
            "blocklist_changes",
            self.inner.blocklist_changes(list, after, limit),
        )
        .await
    }
    async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>, StorageError> {
        self.call(
            "blocklist_page",
            self.inner.blocklist_page(list, after_hash, limit),
        )
        .await
    }
    async fn blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<BlockedHash>, StorageError> {
        self.call("blocklist_get", self.inner.blocklist_get(list, hash))
            .await
    }
}

#[async_trait::async_trait]
impl AuthStore for Stalled {
    async fn auth_key(&self) -> Result<Option<SharedKey>, StorageError> {
        self.call("auth_key", self.inner.auth_key()).await
    }
    async fn publish_auth_key(
        &self, public_key: &str, node: &str,
    ) -> Result<SharedKey, StorageError> {
        self.call(
            "publish_auth_key",
            self.inner.publish_auth_key(public_key, node),
        )
        .await
    }
    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<(), StorageError> {
        self.call(
            "replace_auth_key",
            self.inner.replace_auth_key(public_key, node),
        )
        .await
    }
    async fn add_revocation(&self, revocation: &Revocation) -> Result<(), StorageError> {
        self.call("add_revocation", self.inner.add_revocation(revocation))
            .await
    }
    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool, StorageError> {
        self.call(
            "remove_revocation",
            self.inner.remove_revocation(revocation),
        )
        .await
    }
    async fn revocations(&self) -> Result<Vec<Revocation>, StorageError> {
        self.call("revocations", self.inner.revocations()).await
    }
}
