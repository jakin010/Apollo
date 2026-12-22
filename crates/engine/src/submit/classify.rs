use std::sync::Arc;
use std::time::Instant;

use apollo_config::{Config, PlanConfig, PlanProblem};
use apollo_domain::model::ModelName;
use apollo_domain::plan::{Plan, PlanChoice, ValueRef};
use apollo_domain::task::{Task, TaskKind, TaskState};
use apollo_domain::{Input, Modality, ModelInput};
use apollo_storage::dto::TaskInput;
use apollo_storage::{Lease, StorageError};

use super::{Claim, Classified, ClassifySubmission, Content, Submit};
use crate::admission::Reservation;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::live::Live;
use crate::uploads::StagedUpload;

/// What a new task's store takes and owns while it runs: the task, its
/// encoded plan and its input, its staged upload and its place in admission.
struct Stored {
    task: Task,
    plan: Vec<u8>,
    input: TaskInput,
    upload: Option<StagedUpload>,
    reservation: Reservation,
}

impl Submit {
    /// Stores a Classify task owned by `owner` (the submitting token's
    /// subject; `None` with authentication disabled), with its plan from
    /// `live` stored as a revision, claimed by this node and handed to its
    /// [`RunsSubmitted`](super::RunsSubmitted) once stored (see [`Classified::claim`]). A staged upload is checked against what the
    /// submission expected, and left for the task to read; it is removed when
    /// no task takes it, but kept after a database timeout while the task was
    /// being created, when the task may have been stored.
    ///
    /// A `request_id` that `owner` used before returns that task
    /// (`existing`) when the request is the same, and fails with
    /// [`EngineError::RequestConflict`] when it isn't, or with
    /// [`EngineError::Precondition`] when that task was deleted. A submission
    /// refused for any other reason stores no task, so its `request_id` stays
    /// free.
    ///
    /// A new task takes a place in admission (see
    /// [`Admission::admit`](crate::admission::Admission::admit)),
    /// held under its id until it is released; a refusal there is
    /// [`EngineError::Overloaded`], and a failed store gives the place back.
    ///
    /// Once the task is being stored, dropping this future doesn't stop the
    /// store: it finishes in a task of its own, which keeps the upload and the
    /// place for a task that lands, and hands the task over to be run.
    pub(crate) async fn classify(
        &self, live: &Live, submission: ClassifySubmission, owner: Option<String>,
    ) -> Result<Classified, EngineError> {
        let request_hash = submission.request_hash();
        let ClassifySubmission {
            plan,
            content,
            profile,
            request_id,
            metadata,
            expected_blake3,
            expected_size,
        } = submission;
        let (input, upload) = match content {
            Content::Input(Input::Bytes { .. }) => {
                return Err(EngineError::Invalid(
                    "a submission's bytes come as an upload, not as a file path".into(),
                ));
            }
            Content::Input(input) => (input, None),
            Content::Data(upload) | Content::Stream(upload) => {
                upload.check(expected_blake3.as_ref(), expected_size)?;
                (upload.input(), Some(upload))
            }
        };

        let config = &live.config;
        if let Some(request_id) = &request_id {
            let earlier = Submit::within(
                config,
                self.repeat_of(owner.as_deref(), request_id, &request_hash),
            )
            .await?;
            if let Some(id) = earlier {
                return Ok(Classified::existing(id));
            }
        }

        let plan = Self::plan(live, &plan)?;
        Self::check_input(config, &plan, &input)?;
        let encoded = serde_json::to_vec(&plan).map_err(StorageError::from)?;
        let revision = blake3::hash(&encoded).to_hex().to_string();
        let models: Vec<String> = plan.models().into_iter().map(ToString::to_string).collect();
        let reservation = self.admission.admit(live, &models)?;

        let mut task = Task::new(
            uuid::Uuid::new_v4().to_string(),
            TaskKind::Classify,
            revision,
            profile,
            owner,
        );
        task.request_id = request_id;
        task.request_hash = Some(request_hash);
        task.metadata = metadata;
        let stored = Stored {
            task,
            plan: encoded,
            input: TaskInput::new(input),
            upload,
            reservation,
        };
        let submit = self.clone();
        let config = Arc::clone(config);
        tokio::spawn(async move { submit.persist(&config, stored).await })
            .await
            .unwrap_or_else(|e| Err(EngineError::Join(format!("storing a classify task: {e}"))))
    }

    /// Stores the revision and the task of `stored`, each within
    /// `[database].timeout` of `config`, the task with a lease for this node.
    async fn persist(self, config: &Config, stored: Stored) -> Result<Classified, EngineError> {
        let Stored {
            task,
            plan,
            input,
            upload,
            reservation,
        } = stored;
        // A failure here drops the upload and the place: no task was stored.
        Submit::within(config, async {
            Ok(self.store.put_revision(&task.revision, &plan).await?)
        })
        .await?;

        let token = uuid::Uuid::new_v4().to_string();
        let lease = Lease::new(&token, &self.node, &self.process, self.lease_ttl);
        // An upload is on this node's disk: only this node can run the task.
        let pinned_here = upload.is_some();
        let pin = pinned_here.then_some(self.node.as_str());
        let claimed_at = Instant::now();
        let created = Submit::within(config, async {
            Ok(self
                .store
                .create_task(&task, &input, None, Some(&lease), pin)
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
                    self.repeat_of(task.owner.as_deref(), &request_id, request_hash),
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
                if e.is_storage_timeout()
                    && let Some(upload) = upload
                {
                    upload.keep();
                }
                Err(e)
            }
        }
    }

    /// The task `owner` stored with `request_id`, when it was made from the
    /// request `request_hash`; [`EngineError::RequestConflict`] when it was
    /// made from another. A deleted one is refused whatever the request is,
    /// until retention forgets it: a tombstone has no hash to compare.
    async fn repeat_of(
        &self, owner: Option<&str>, request_id: &str, request_hash: &str,
    ) -> Result<Option<String>, EngineError> {
        let Some(found) = self.store.task_by_request(owner, request_id).await? else {
            return Ok(None);
        };
        let Some(task) = self.store.get_task(&found.task_id).await? else {
            // Purged between the two reads.
            return Ok(None);
        };
        if task.state == TaskState::Deleted {
            return Err(EngineError::Precondition(format!(
                "task `{}` was deleted; use a new request_id",
                found.task_id
            )));
        }
        if found.request_hash.as_deref() != Some(request_hash) {
            return Err(EngineError::RequestConflict(request_id.to_string()));
        }
        Ok(Some(found.task_id))
    }

    /// The plan `choice` names: a configured plan that is enabled, or one
    /// stage running the given models.
    fn plan(live: &Live, choice: &PlanChoice) -> Result<Plan, EngineError> {
        match choice {
            PlanChoice::Named(name) => match live.catalog.plan(name) {
                None => Err(EngineError::UnknownPlan(name.clone())),
                Some(Err(reason)) => Err(EngineError::PlanDisabled(reason)),
                Some(Ok(plan)) => Ok(plan),
            },
            PlanChoice::Models(models) => {
                let names: Vec<&str> = models.iter().map(ModelName::as_str).collect();
                let name = format!("[{}]", names.join(", "));
                PlanConfig::from_models(models.iter().cloned())
                    .compile(&name, &live.catalog.models())
                    .map(|compiled| compiled.plan)
                    .map_err(|e| match e.problem {
                        PlanProblem::UnknownModel { model, .. } => {
                            EngineError::UnknownModel(model.to_string())
                        }
                        PlanProblem::DuplicateStep(step) => {
                            EngineError::Incompatible(format!("model '{step}' is listed twice"))
                        }
                        _ => EngineError::Invalid(e.to_string()),
                    })
            }
        }
    }

    /// Every model of `plan` is enabled, each step reading the input takes
    /// its modality, and inline text is within `[limits].max_text`.
    fn check_input(config: &Config, plan: &Plan, input: &Input) -> Result<(), EngineError> {
        let modality = input.modality();
        for step in plan.steps() {
            let label = step.model.as_str();
            let model = config.enabled_model(label)?;
            if step.from != ValueRef::Input {
                continue;
            }
            // Image models take images, and video as a per-frame scan (with
            // a configured video_strategy); text models take text.
            let takes = model.architecture.input();
            match (modality, takes) {
                (Modality::Image, ModelInput::Image) | (Modality::Text, ModelInput::Text) => {}
                (Modality::Video, ModelInput::Image) => match &model.video_strategy {
                    Some(strategy) if config.strategies.contains_key(strategy) => {}
                    Some(strategy) => {
                        return Err(EngineError::Config(format!(
                            "model '{label}' references unknown strategy '{strategy}'"
                        )));
                    }
                    None => {
                        return Err(EngineError::Incompatible(format!(
                            "model '{label}' needs a video_strategy to accept video input"
                        )));
                    }
                },
                (Modality::Audio, _) => {
                    return Err(EngineError::Incompatible(
                        "audio input is not supported yet".into(),
                    ));
                }
                (Modality::Image | Modality::Video | Modality::Text, _) => {
                    let kind = match takes {
                        ModelInput::Image => "an image",
                        ModelInput::Text => "a text",
                    };
                    return Err(EngineError::Incompatible(format!(
                        "model '{label}' is {kind} model and does not take {} input",
                        modality.as_str()
                    )));
                }
            }
        }
        // Inline text is checked now; an uploaded one when it is read.
        if let Input::Text(text) = input
            && let Some(max) = config.limits.max_text_bytes()
            && text.len() as u64 > max
        {
            return Err(EngineError::Incompatible(format!(
                "the text is {} bytes, over the {max}-byte limit ([limits].max_text)",
                text.len()
            )));
        }
        Ok(())
    }
}
