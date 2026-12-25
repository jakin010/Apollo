use std::sync::Arc;
use std::time::Instant;

use apollo_config::Config;
use apollo_domain::Input;
use apollo_domain::task::Task;
use apollo_media::LocalMedia;
use apollo_storage::dto::{NewJudge, TaskInput};
use apollo_storage::{Lease, StorageError};

use super::{Claim, Classified, Submit};
use crate::admission::Reservation;
use crate::error::EngineError;
use crate::uploads::StagedUpload;

/// What a new task's store takes and owns while it runs: the task, the bytes
/// of its revision (its plan or policy) and its input, a judge's own data, its
/// staged upload and its place in admission.
pub(super) struct Stored {
    pub(super) task: Task,
    pub(super) revision: Vec<u8>,
    pub(super) input: TaskInput,
    /// `Some` for a Judge task, and only for one.
    pub(super) judge: Option<NewJudge>,
    pub(super) upload: Option<StagedUpload>,
    pub(super) reservation: Reservation,
}

impl Stored {
    /// Whether the run may read a file on this node's disk, which no other
    /// node may have: an upload, or a local file as main source or fallback.
    fn reads_this_disk(&self) -> bool {
        match self.input.input.as_input() {
            Some(Input::Bytes { .. }) => true,
            Some(Input::Image(url) | Input::Video(url) | Input::Audio(url)) => {
                LocalMedia::is_local_source(&url.main)
                    || url
                        .fallback
                        .as_deref()
                        .is_some_and(LocalMedia::is_local_source)
            }
            Some(Input::Text(_)) | None => false,
        }
    }
}

impl Submit {
    /// Stores the revision and the task of `stored`, each within
    /// `[database].timeout` of `config`, the task with a lease for this node,
    /// and hands it over to be run. A request that another submission of it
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
        let pinned_here = stored.reads_this_disk();
        let Stored {
            task,
            revision,
            input,
            judge,
            upload,
            reservation,
        } = stored;
        // A failure here drops the upload and the place: no task was stored.
        Submit::within(config, async {
            Ok(self.store.put_revision(&task.revision, &revision).await?)
        })
        .await?;

        let token = uuid::Uuid::new_v4().to_string();
        let lease = Lease::new(&token, &self.node, &self.process, self.lease_ttl);
        let pin = pinned_here.then_some(self.node.as_str());
        let claimed_at = Instant::now();
        let created = Submit::within(config, async {
            Ok(self
                .store
                .create_task(&task, &input, judge.as_ref(), Some(&lease), pin)
                .await)
        })
        .await;
        match created {
            Ok(Ok(())) => {
                if let Some(upload) = upload {
                    upload.keep();
                }
                self.admission.hold(&task.id, reservation);
                tracing::info!(task = %task.id, revision = %task.revision, "task submitted");
                let claim = Claim {
                    token,
                    claimed_at,
                    pinned_here,
                    deadline_in: judge.map(|judge| judge.deadline),
                };
                self.runs.run_submitted(&task.id, claim.clone());
                Ok(Classified {
                    id: task.id,
                    existing: false,
                    claim: Some(claim),
                })
            }
            Ok(Err(StorageError::RequestExists(request_id))) => {
                // A concurrent submission of the request stored its task
                // first: this one's was not stored, whatever the re-read says.
                drop(upload);
                drop(reservation);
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
                // The task may still land: its upload stays for it.
                if e.is_storage_timeout() {
                    if let Some(upload) = upload {
                        upload.keep();
                    }
                    self.runs.give_up(&task.id, token);
                }
                Err(e)
            }
        }
    }
}
