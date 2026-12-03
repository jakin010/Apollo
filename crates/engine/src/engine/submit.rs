//! Submitting a task, and finding the one an earlier submission made.

use std::sync::{Arc, Weak};
use std::time::Instant;

use apollo_domain::{Input, Item, Task};
use apollo_storage::StorageError;

use super::joined;
use crate::error::EngineError;
use crate::ext::TaskExt;
use crate::{Engine, Submission, Submitted};

impl Engine {
    /// Validate, persist, and start a task owned by `owner` (the submitting
    /// token's subject; `None` when authentication is disabled). Returns its id
    /// immediately; processing continues in the background. Validation is
    /// synchronous, so a bad request is rejected before anything is written.
    ///
    /// With a `request_id` that `owner` already used, the earlier task is
    /// returned instead (`existing`), whatever this submission contains. The
    /// caller then owns an `Input::Bytes` file it staged, as it does when
    /// `submit` fails.
    pub async fn submit(
        &self, submission: Submission, owner: Option<String>,
    ) -> Result<Submitted, EngineError> {
        let result = self.submit_once(submission, owner).await;
        self.record_submission(result.as_ref().map(|s| s.existing));
        result
    }

    /// Count a submission's outcome: `Ok(existing)` or the error it got.
    pub(super) fn record_submission(&self, outcome: Result<bool, &EngineError>) {
        let metrics = &self.inner.metrics;
        metrics.submission(match outcome {
            Ok(true) => "existing",
            Ok(false) => "accepted",
            Err(EngineError::Overloaded { reason, .. }) => {
                metrics.overloaded(*reason);
                "overloaded"
            }
            // `Precondition`: a repeat of a deleted task's key. (One whose task
            // was deleted before the call came in is refused by the server
            // before it is submitted, and isn't counted.)
            Err(
                EngineError::UnknownModel(_)
                | EngineError::Incompatible(_)
                | EngineError::Config(_)
                | EngineError::Invalid(_)
                | EngineError::Precondition(_),
            ) => "invalid",
            Err(_) => "error",
        });
    }

    async fn submit_once(
        &self, submission: Submission, owner: Option<String>,
    ) -> Result<Submitted, EngineError> {
        let (serialized, earlier) = self
            .within(async {
                let Some(rid) = &submission.request_id else {
                    return Ok((None, None));
                };
                let serialized = self.request_lock(owner.as_deref(), rid).lock_owned().await;
                let earlier = self
                    .inner
                    .storage
                    .find_task_by_request(owner.as_deref(), rid)
                    .await?;
                Ok((Some(serialized), earlier))
            })
            .await?;
        if let Some(id) = earlier {
            self.refuse_deleted(&id).await?;
            return Ok(Submitted { id, existing: true });
        }

        let (models, pipeline) = self.resolve(&submission.input, &submission.run)?;

        // Backpressure: shed load instead of growing memory without bound.
        self.check_memory()?;
        let reservation = self.reserve(&models)?;

        // A keyed task's id comes from its key, so two instances sharing the
        // database can't both store one: the second finds the first.
        let id = match &submission.request_id {
            Some(rid) => request_task_id(owner.as_deref(), rid),
            None => uuid::Uuid::new_v4().to_string(),
        };
        let mut item = Item::new(submission.input, models, pipeline);
        if matches!(item.input, Input::Bytes { .. }) {
            item.content_hash = submission.content_hash;
        }
        let mut task = Task::new(id.clone(), vec![item], owner);
        task.metadata = submission.metadata;
        task.request_id = submission.request_id;

        // Store and start the task in a task of its own, which this call only
        // waits for. A caller that goes away meanwhile (a client cancel or
        // deadline drops this future) then neither leaks the reservation nor
        // leaves a stored task that nothing runs: the write finishes, and the
        // task either starts or gives the reservation back. The idempotency
        // lock is held until the task is stored, for the same reason. So this
        // wait is limited ([database].timeout) but the store isn't: a caller
        // told the database is unavailable leaves a task that is stored and
        // starts once it answers, which a retry with the same `request_id` gets.
        let engine = self.clone();
        let stored = tokio::spawn(async move {
            let _serialized = serialized;
            let token = uuid::Uuid::new_v4().to_string();
            // Node-local input stays with this node.
            let pin = task.pinned_input().then(|| engine.inner.node.as_str());
            let claimed_at = Instant::now();
            match engine
                .inner
                .storage
                .create_task(&task, Some(&engine.lease(&token)), pin)
                .await
            {
                Ok(()) => {}
                // Another instance stored this key's task after this one
                // looked for it: that's the task.
                Err(StorageError::TaskExists(_)) if task.request_id.is_some() => {
                    return Ok(true);
                }
                Err(e) => return Err(e.into()),
            }
            engine.note_uploads(&task);
            tracing::info!(task = %task.id, "task submitted");
            match engine.register(&task.id, token.clone(), claimed_at) {
                Some(run) => {
                    let runner = engine.clone();
                    tokio::spawn(
                        async move { runner.run_task(task, run, vec![reservation]).await },
                    );
                }
                // Stopping: the next start (or another instance) runs it.
                None => engine.release(&task.id, &token).await,
            }
            Ok::<bool, EngineError>(false)
        });
        let existing = self.within(joined(stored)).await?;
        if existing {
            self.refuse_deleted(&id).await?;
        }
        Ok(Submitted { id, existing })
    }

    /// Refuse a repeat of a `request_id` whose task `id` was deleted
    /// ([`EngineError::Precondition`]): the key is not run again until
    /// retention forgets the tombstone.
    pub async fn refuse_deleted(&self, id: &str) -> Result<(), EngineError> {
        match self.get_task(id).await? {
            Some(task) if task.state == apollo_domain::TaskState::Deleted => Err(
                EngineError::Precondition(format!("task '{id}' was deleted; use a new request_id")),
            ),
            _ => Ok(()),
        }
    }

    /// Like [`Engine::find_request`], but first waits for submissions still
    /// storing their task, so a repeat that arrives meanwhile finds it instead
    /// of being checked as a new submission (and maybe refused as overloaded
    /// by the first one's reservation).
    pub async fn find_request_settled(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<String>, EngineError> {
        let lock = self.request_lock(owner, request_id);
        self.within(async {
            let _settled = lock.lock().await;
            Ok(self
                .inner
                .storage
                .find_task_by_request(owner, request_id)
                .await?)
        })
        .await
    }

    /// The task `owner` submitted with `request_id`, if any.
    pub async fn find_request(
        &self, owner: Option<&str>, request_id: &str,
    ) -> Result<Option<String>, EngineError> {
        self.within(async {
            Ok(self
                .inner
                .storage
                .find_task_by_request(owner, request_id)
                .await?)
        })
        .await
    }

    /// The lock for submissions with `owner`'s `request_id`.
    fn request_lock(&self, owner: Option<&str>, request_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .inner
            .idempotency
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Forget keys nobody holds any more, so this stays as small as the
        // number of keyed submissions in progress.
        locks.retain(|_, lock| lock.strong_count() > 0);
        let key = (owner.map(str::to_string), request_id.to_string());
        if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key, Arc::downgrade(&lock));
        lock
    }
}

/// The id of the task `owner` submits with `request_id`: a UUID made from a
/// SHA-256 hash of both, the same on every instance.
pub(crate) fn request_task_id(owner: Option<&str>, request_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"apollo task\0");
    match owner {
        Some(owner) => {
            hash.update([1]);
            hash.update((owner.len() as u64).to_be_bytes());
            hash.update(owner.as_bytes());
        }
        None => hash.update([0]),
    }
    hash.update(request_id.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash.finalize()[..16]);
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}
