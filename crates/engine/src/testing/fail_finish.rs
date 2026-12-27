//! [`FailFinish`]: the new [`Storage`] failing its finishes, content-hash
//! writes, deletes and fences on demand.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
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

/// A store that fails the next `failures` finishes of a task, as when the
/// database drops the connection then; the next `hash_failures` result
/// batches that carry a content hash; and the next `delete_failures` deletes
/// and `fence_failures` fences of a subject, once they have landed. Of the
/// deletes only the next `deletes_through` reach the database, all of them to
/// begin with; each one after those fails and changes nothing. Everything else
/// goes to `inner`.
pub struct FailFinish {
    pub inner: Arc<dyn Storage>,
    pub failures: Arc<AtomicU32>,
    pub hash_failures: Arc<AtomicU32>,
    pub delete_failures: Arc<AtomicU32>,
    pub deletes_through: Arc<AtomicU32>,
    pub fence_failures: Arc<AtomicU32>,
}

impl FailFinish {
    pub fn new(inner: Arc<dyn Storage>, failures: u32) -> Self {
        Self {
            inner,
            failures: Arc::new(AtomicU32::new(failures)),
            hash_failures: Arc::default(),
            delete_failures: Arc::default(),
            deletes_through: Arc::new(AtomicU32::new(u32::MAX)),
            fence_failures: Arc::default(),
        }
    }
}

/// Whether one of `left` calls was left, which is one fewer now.
fn took_one(left: &AtomicU32) -> bool {
    left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

#[async_trait::async_trait]
impl TaskStore for FailFinish {
    async fn create_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, lease: Option<&Lease<'_>>,
        pin: Option<&str>,
    ) -> Result<(), StorageError> {
        self.inner.create_task(task, input, judge, lease, pin).await
    }
    async fn store_task(
        &self, task: &Task, input: &TaskInput, judge: Option<&NewJudge>, new: &NewTask,
        lease: Option<&TaskLease<'_>>,
    ) -> Result<Duration, StorageError> {
        self.inner.store_task(task, input, judge, new, lease).await
    }
    async fn get_task(&self, id: &str) -> Result<Option<Task>, StorageError> {
        self.inner.get_task(id).await
    }
    async fn task_by_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<RequestMatch>, StorageError> {
        self.inner.task_by_request(owner, request_id).await
    }
    async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskPage, StorageError> {
        self.inner.list_tasks(query).await
    }
    async fn count_tasks_by_state(&self) -> Result<Vec<(TaskState, u64)>, StorageError> {
        self.inner.count_tasks_by_state().await
    }
    async fn set_task_state(
        &self, id: &str, state: TaskState, fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner.set_task_state(id, state, fence).await
    }
    async fn request_cancel(&self, id: &str) -> Result<CancelAsked, StorageError> {
        self.inner.request_cancel(id).await
    }
    async fn finish_task(
        &self, id: &str, fence: Fence<'_>, delivery: Delivery<'_>, finish: &Finish,
    ) -> Result<Finished, StorageError> {
        if took_one(&self.failures) {
            return Err(StorageError::Surreal("Connection reset".into()));
        }
        self.inner.finish_task(id, fence, delivery, finish).await
    }
    async fn delete_task(&self, id: &str) -> Result<Option<DeletedTask>, StorageError> {
        if !took_one(&self.deletes_through) {
            return Err(StorageError::Surreal("Connection reset".into()));
        }
        let deleted = self.inner.delete_task(id).await;
        if took_one(&self.delete_failures) {
            return Err(StorageError::Contended("write conflict".into()));
        }
        deleted
    }
    async fn purge_finished_before(&self, cutoff_unix_secs: i64) -> Result<u64, StorageError> {
        self.inner.purge_finished_before(cutoff_unix_secs).await
    }
}

#[async_trait::async_trait]
impl TaskInputStore for FailFinish {
    async fn task_input(&self, task_id: &str) -> Result<Option<TaskInput>, StorageError> {
        self.inner.task_input(task_id).await
    }
    async fn passthrough(
        &self, task_id: &str,
    ) -> Result<Option<BTreeMap<String, String>>, StorageError> {
        self.inner.passthrough(task_id).await
    }
}

#[async_trait::async_trait]
impl TaskRefStore for FailFinish {
    async fn task_refs(&self, task_id: &str) -> Result<Vec<TaskRef>, StorageError> {
        self.inner.task_refs(task_id).await
    }
    async fn source_ids(
        &self, task_id: &str, scope: &OwnerScope,
    ) -> Result<Vec<String>, StorageError> {
        self.inner.source_ids(task_id, scope).await
    }
    async fn source_heads(&self, ids: &[String]) -> Result<Vec<SourceHead>, StorageError> {
        self.inner.source_heads(ids).await
    }
    async fn source_results(
        &self, ids: &[String], models: &[ModelName],
    ) -> Result<BTreeMap<String, Vec<SourceStep>>, StorageError> {
        self.inner.source_results(ids, models).await
    }
}

#[async_trait::async_trait]
impl JudgementStore for FailFinish {
    async fn judgement(&self, task_id: &str) -> Result<Option<Judgement>, StorageError> {
        self.inner.judgement(task_id).await
    }
    async fn judgements(
        &self, task_ids: &[String],
    ) -> Result<BTreeMap<String, Judgement>, StorageError> {
        self.inner.judgements(task_ids).await
    }
}

#[async_trait::async_trait]
impl SubjectStore for FailFinish {
    async fn fence_subject(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>, StorageError> {
        let fenced = self.inner.fence_subject(hash, judge, scope).await;
        if took_one(&self.fence_failures) {
            return Err(StorageError::Contended("write conflict".into()));
        }
        fenced
    }
    async fn subject_tasks(
        &self, hash: &KeyedHash, judge: Option<&JudgeName>, scope: &OwnerScope,
    ) -> Result<Vec<String>, StorageError> {
        self.inner.subject_tasks(hash, judge, scope).await
    }
    async fn tasks_under_other_secrets(
        &self, secret_id: &SecretId, scope: &OwnerScope,
    ) -> Result<u64, StorageError> {
        self.inner.tasks_under_other_secrets(secret_id, scope).await
    }
}

#[async_trait::async_trait]
impl SubjectSecretStore for FailFinish {
    async fn secret_id(&self) -> Result<Option<SecretId>, StorageError> {
        self.inner.secret_id().await
    }
    async fn publish_secret_id(&self, id: &SecretId, node: &str) -> Result<SecretId, StorageError> {
        self.inner.publish_secret_id(id, node).await
    }
    async fn replace_secret_id(&self, id: &SecretId, node: &str) -> Result<(), StorageError> {
        self.inner.replace_secret_id(id, node).await
    }
}

#[async_trait::async_trait]
impl RevisionStore for FailFinish {
    async fn put_revision(&self, hash: &str, plan: &[u8]) -> Result<(), StorageError> {
        self.inner.put_revision(hash, plan).await
    }
    async fn revision(&self, hash: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.inner.revision(hash).await
    }
}

#[async_trait::async_trait]
impl ResultStore for FailFinish {
    async fn write_batch(
        &self, task_id: &str, fence: Fence<'_>, updates: &[(Slot, Update)],
    ) -> Result<bool, StorageError> {
        let hashes = updates
            .iter()
            .any(|(_, update)| update.content_hash.is_some());
        if hashes && took_one(&self.hash_failures) {
            return Err(StorageError::Surreal("write conflict".into()));
        }
        self.inner.write_batch(task_id, fence, updates).await
    }
    async fn clear_results(
        &self, task_id: &str, fence: Fence<'_>, units: &[Unit],
    ) -> Result<bool, StorageError> {
        self.inner.clear_results(task_id, fence, units).await
    }
    async fn results(&self, task_id: &str) -> Result<Vec<(Slot, Update)>, StorageError> {
        self.inner.results(task_id).await
    }
}

#[async_trait::async_trait]
impl SampleStore for FailFinish {
    async fn append_samples(
        &self, task_id: &str, slot: &Slot, mr1: &str, samples: &[Sample], fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .append_samples(task_id, slot, mr1, samples, fence)
            .await
    }
    async fn load_samples(
        &self, task_id: &str, slot: &Slot,
    ) -> Result<Vec<(Sample, Option<String>)>, StorageError> {
        self.inner.load_samples(task_id, slot).await
    }
}

#[async_trait::async_trait]
impl LeaseStore for FailFinish {
    fn several_mains(&self) -> bool {
        self.inner.several_mains()
    }
    async fn claimable_tasks(&self, query: &ClaimQuery) -> Result<Vec<Claimable>, StorageError> {
        self.inner.claimable_tasks(query).await
    }
    async fn claim_task(
        &self, id: &str, lease: &Lease<'_>, mode: ClaimMode, grace: Duration,
    ) -> Result<Option<Claim>, StorageError> {
        self.inner.claim_task(id, lease, mode, grace).await
    }
    async fn renew_claims(
        &self, held: &[Held], ttl: Duration,
    ) -> Result<Vec<Renewal>, StorageError> {
        self.inner.renew_claims(held, ttl).await
    }
    async fn release_claims(&self, held: &[Held]) -> Result<u64, StorageError> {
        self.inner.release_claims(held).await
    }
}

#[async_trait::async_trait]
impl LineStore for FailFinish {
    async fn waiting(&self, query: &LineQuery) -> Result<LineView, StorageError> {
        self.inner.waiting(query).await
    }
    async fn still_waiting(
        &self, tasks: &[(String, i64)],
    ) -> Result<Vec<(String, i64)>, StorageError> {
        self.inner.still_waiting(tasks).await
    }
    async fn take(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, started: bool,
    ) -> Result<Option<Claim>, StorageError> {
        self.inner.take(task, lease, started).await
    }
    async fn take_to_end(
        &self, task: &WaitingTask, lease: &TaskLease<'_>, reason: EndReason,
    ) -> Result<Option<Claim>, StorageError> {
        self.inner.take_to_end(task, lease, reason).await
    }
    async fn renew(&self, held: &[Held], ttl: Duration) -> Result<Vec<Renewed>, StorageError> {
        self.inner.renew(held, ttl).await
    }
    async fn start(&self, id: &str, token: &str) -> Result<bool, StorageError> {
        self.inner.start(id, token).await
    }
    async fn free(&self, id: &str, token: &str, freed: &Freed) -> Result<FreeEnd, StorageError> {
        self.inner.free(id, token, freed).await
    }
    async fn move_claim(
        &self, id: &str, token: &str, lease: &TaskLease<'_>,
    ) -> Result<bool, StorageError> {
        self.inner.move_claim(id, token, lease).await
    }
    async fn lapsed(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<LapsedTask>, StorageError> {
        self.inner.lapsed(after, limit).await
    }
    async fn overdue(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<OverdueTask>, StorageError> {
        self.inner.overdue(after, limit).await
    }
    async fn cancelled_waiting(
        &self, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>, StorageError> {
        self.inner.cancelled_waiting(after, limit).await
    }
    async fn waiting_kinds(&self) -> Result<Vec<WaitingKind>, StorageError> {
        self.inner.waiting_kinds().await
    }
    async fn waiting_of(
        &self, revision: &str, after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<WaitingTask>, StorageError> {
        self.inner.waiting_of(revision, after, limit).await
    }
    async fn tied_to_gone(
        &self, alive: &[String], after: Option<&FoundCursor>, limit: usize,
    ) -> Result<Found<TiedTask>, StorageError> {
        self.inner.tied_to_gone(alive, after, limit).await
    }
    async fn held_by_mains(&self) -> Result<Vec<HeldClaim>, StorageError> {
        self.inner.held_by_mains().await
    }
    async fn retie_all(&self, name: &str) -> Result<u64, StorageError> {
        self.inner.retie_all(name).await
    }
    async fn waiting_counts(&self, limit: u32) -> Result<Vec<WaitingCount>, StorageError> {
        self.inner.waiting_counts(limit).await
    }
    async fn unfinished_of(&self, judge: &JudgeName, limit: u32) -> Result<u32, StorageError> {
        self.inner.unfinished_of(judge, limit).await
    }
    async fn waiting_of_judge(&self, judge: &JudgeName, limit: u32) -> Result<u32, StorageError> {
        self.inner.waiting_of_judge(judge, limit).await
    }
    async fn held_by(&self, name: &str) -> Result<u32, StorageError> {
        self.inner.held_by(name).await
    }
    async fn claims_of(&self, name: &str) -> Result<Vec<HeldClaim>, StorageError> {
        self.inner.claims_of(name).await
    }
    async fn position(&self, id: &str) -> Result<u32, StorageError> {
        self.inner.position(id).await
    }
    async fn uploads_of(&self, name: &str) -> Result<Vec<PathBuf>, StorageError> {
        self.inner.uploads_of(name).await
    }
    async fn unfinished_uploads(&self) -> Result<Vec<PathBuf>, StorageError> {
        self.inner.unfinished_uploads().await
    }
}

#[async_trait::async_trait]
impl NodeStore for FailFinish {
    async fn put_node(&self, node: &Node) -> Result<bool, StorageError> {
        self.inner.put_node(node).await
    }
    async fn join_node(&self, node: &Node) -> Result<(), StorageError> {
        self.inner.join_node(node).await
    }
    async fn stop_node(&self, name: &str, process: &str) -> Result<bool, StorageError> {
        self.inner.stop_node(name, process).await
    }
    async fn nodes(&self) -> Result<Vec<SeenNode>, StorageError> {
        self.inner.nodes().await
    }
    async fn check_form(&self) -> Result<(), StorageError> {
        self.inner.check_form().await
    }
    async fn remove_old_nodes(&self) -> Result<u64, StorageError> {
        self.inner.remove_old_nodes().await
    }
}

#[async_trait::async_trait]
impl OutboxStore for FailFinish {
    async fn pending_events(&self) -> Result<Vec<PendingEvent>, StorageError> {
        self.inner.pending_events().await
    }
    async fn count_pending_events(&self) -> Result<u64, StorageError> {
        self.inner.count_pending_events().await
    }
    async fn claim_pending_events(
        &self, holder: &str, target: Option<&str>, mode: ClaimMode, ttl: Duration, limit: usize,
    ) -> Result<Vec<PendingEvent>, StorageError> {
        self.inner
            .claim_pending_events(holder, target, mode, ttl, limit)
            .await
    }
    async fn renew_event_claims(
        &self, holder: &str, events: &[PendingEvent], ttl: Duration,
    ) -> Result<Vec<bool>, StorageError> {
        self.inner.renew_event_claims(holder, events, ttl).await
    }
    async fn release_event_claim(&self, task_id: &str, holder: &str) -> Result<bool, StorageError> {
        self.inner.release_event_claim(task_id, holder).await
    }
    async fn mark_event_delivered(
        &self, task_id: &str, holder: &str,
    ) -> Result<bool, StorageError> {
        self.inner.mark_event_delivered(task_id, holder).await
    }
}

#[async_trait::async_trait]
impl CacheStore for FailFinish {
    async fn cache_lookup(
        &self, content_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<Value>, StorageError> {
        self.inner
            .cache_lookup(content_hash, model, sr1, fresh_after)
            .await
    }
    async fn cache_lookup_many(
        &self, content_hashes: &[String], model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<BTreeMap<String, Value>, StorageError> {
        self.inner
            .cache_lookup_many(content_hashes, model, sr1, fresh_after)
            .await
    }
    async fn cache_store(
        &self, task_id: &str, content_hash: &str, model: &str, sr1: &str, output: &Value,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .cache_store(task_id, content_hash, model, sr1, output, fence)
            .await
    }
    async fn url_cache_lookup(
        &self, url_hash: &str, model: &str, sr1: &str, fresh_after: i64,
    ) -> Result<Option<String>, StorageError> {
        self.inner
            .url_cache_lookup(url_hash, model, sr1, fresh_after)
            .await
    }
    async fn url_cache_store(
        &self, task_id: &str, url_hash: &str, model: &str, sr1: &str, content_hash: &str,
        fence: Fence<'_>,
    ) -> Result<bool, StorageError> {
        self.inner
            .url_cache_store(task_id, url_hash, model, sr1, content_hash, fence)
            .await
    }
    async fn purge_cache_before(&self, cutoff: i64) -> Result<u64, StorageError> {
        self.inner.purge_cache_before(cutoff).await
    }
}

#[async_trait::async_trait]
impl BlocklistStore for FailFinish {
    async fn blocklist_create(&self, list: &str) -> Result<ListHeader, StorageError> {
        self.inner.blocklist_create(list).await
    }
    async fn blocklist_header(&self, list: &str) -> Result<Option<ListHeader>, StorageError> {
        self.inner.blocklist_header(list).await
    }
    async fn blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion, StorageError> {
        self.inner.blocklist_apply(list, adds, removes, actor).await
    }
    async fn blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(ListVersion, Vec<String>), StorageError> {
        self.inner
            .blocklist_remove_reference(list, reference, actor)
            .await
    }
    async fn blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>, StorageError> {
        self.inner.blocklist_changes(list, after, limit).await
    }
    async fn blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>, StorageError> {
        self.inner.blocklist_page(list, after_hash, limit).await
    }
    async fn blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<BlockedHash>, StorageError> {
        self.inner.blocklist_get(list, hash).await
    }
}

#[async_trait::async_trait]
impl AuthStore for FailFinish {
    async fn auth_key(&self) -> Result<Option<SharedKey>, StorageError> {
        self.inner.auth_key().await
    }
    async fn publish_auth_key(
        &self, public_key: &str, node: &str,
    ) -> Result<SharedKey, StorageError> {
        self.inner.publish_auth_key(public_key, node).await
    }
    async fn replace_auth_key(&self, public_key: &str, node: &str) -> Result<(), StorageError> {
        self.inner.replace_auth_key(public_key, node).await
    }
    async fn add_revocation(&self, revocation: &Revocation) -> Result<(), StorageError> {
        self.inner.add_revocation(revocation).await
    }
    async fn remove_revocation(&self, revocation: &Revocation) -> Result<bool, StorageError> {
        self.inner.remove_revocation(revocation).await
    }
    async fn revocations(&self) -> Result<Vec<Revocation>, StorageError> {
        self.inner.revocations().await
    }
}
