use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::Input;
use apollo_domain::task::Task;
use apollo_storage::dto::{Freed, NewJudge, NewTask, TaskInput};
use apollo_storage::{Holder, StorageError, TaskLease};

use super::{Claim, Classified, Submit};
use crate::admission::Accepted;
use crate::error::EngineError;
use crate::scheduler::Start;
use crate::uploads::StagedUpload;

/// What a new task's store takes and owns while it runs: the task, the bytes
/// of its revision (its plan or policy) and its input, a judge's own data, its
/// staged upload, its place under the limits, and what it starts with when it
/// starts at once.
pub(super) struct Stored {
    pub(super) task: Task,
    pub(super) revision: Vec<u8>,
    pub(super) input: TaskInput,
    /// `Some` for a Judge task, and only for one.
    pub(super) judge: Option<NewJudge>,
    pub(super) upload: Option<StagedUpload>,
    pub(super) accepted: Accepted,
    /// `None` for a task that goes into the line.
    pub(super) start: Option<Start>,
}

impl Stored {
    /// Whether the run may read a file on this node's disk, which no other
    /// node may have: an upload, or a local file as main source or fallback.
    fn reads_this_disk(&self) -> bool {
        let input = self.input.input.as_input();
        input.is_some_and(Input::reads_local_disk)
    }
}

impl Submit {
    /// Stores the revision and the task of `stored`, each within
    /// `[database].timeout` of `config`: the task with a claim of this node when
    /// it starts at once, and then hands it over to be run, else into the line.
    /// A request that another submission of it
    /// stored first gives that one's task. Dropping this future stops
    /// nothing: the store finishes in a task of its own.
    pub(super) async fn persist(
        &self, config: &Arc<Config>, stored: Stored,
    ) -> Result<Classified, EngineError> {
        let submit = self.clone();
        let config = Arc::clone(config);
        let kind = stored.task.kind.as_str();
        tokio::spawn(async move { submit.persist_now(&config, stored).await })
            .await
            .unwrap_or_else(|e| Err(EngineError::Join(format!("storing a {kind} task: {e}"))))
    }

    async fn persist_now(self, config: &Config, stored: Stored) -> Result<Classified, EngineError> {
        let local = stored.reads_this_disk();
        let Stored {
            task,
            revision,
            input,
            judge,
            upload,
            accepted,
            start,
        } = stored;
        // A failure here drops the upload and the place: no task was stored.
        Submit::within(config, async {
            Ok(self.store.put_revision(&task.revision, &revision).await?)
        })
        .await?;

        let new = NewTask {
            place: task.place.clone(),
            run_on: None,
            max_wait: config.app.max_wait(),
            // No helper can read this disk.
            head_start: if local {
                Duration::ZERO
            } else {
                Freed::HEAD_START
            },
            pin: local.then(|| self.node.clone()),
        };
        let freed = Freed {
            head_start: new.head_start,
            ..Freed::given_back(new.place.clone())
        };
        let token = uuid::Uuid::new_v4().to_string();
        let holder = Holder::Main {
            name: self.node.clone(),
            process: self.process.clone(),
        };
        let lease = start.is_some().then_some(TaskLease {
            token: &token,
            holder: &holder,
            ttl: self.lease_ttl,
        });
        let claimed_at = Instant::now();
        let stored = Submit::within(config, async {
            Ok(self
                .store
                .store_task(&task, &input, judge.as_ref(), &new, lease.as_ref())
                .await)
        })
        .await;
        match stored {
            Ok(Ok(ends_in)) => {
                if let Some(upload) = upload {
                    upload.keep();
                }
                accepted.stored(start.is_none());
                tracing::info!(task = %task.id, revision = %task.revision, waits = start.is_none(), "task submitted");
                let claim = start.map(|start| {
                    let claim = Claim {
                        token,
                        claimed_at,
                        freed,
                        ends_in: Some(ends_in),
                    };
                    self.runs.run_submitted(&task, claim.clone(), start);
                    claim
                });
                if claim.is_none() {
                    self.runs.task_waits();
                }
                Ok(Classified {
                    id: task.id,
                    existing: false,
                    claim,
                })
            }
            Ok(Err(StorageError::RequestExists(request_id))) => {
                // A concurrent submission of the request stored its task
                // first: this one's was not stored, whatever the re-read says.
                drop(upload);
                drop(accepted);
                drop(start);
                let request_hash = task.request_hash.as_deref().unwrap_or_default();
                let earlier = Submit::within(
                    config,
                    self.repeat_of(
                        task.kind,
                        task.owner.as_deref(),
                        Some(&request_id),
                        request_hash,
                    ),
                )
                .await?;
                match earlier {
                    Some(id) => Ok(Classified::existing(id)),
                    // Deleted and purged since: a retry stores a new task.
                    None => Err(StorageError::RequestExists(request_id).into()),
                }
            }
            Ok(Err(e)) => Err(e.into()),
            Err(e) => {
                // The task may still land: its upload stays for it. One without
                // a claim is then in the line.
                if e.is_storage_timeout() {
                    if let Some(upload) = upload {
                        upload.keep();
                    }
                    accepted.stored(true);
                    if start.is_some() {
                        self.runs.give_up(&task.id, token, freed);
                    }
                }
                Err(e)
            }
        }
    }
}
