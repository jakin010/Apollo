use apollo_config::{Config, PlanConfig, PlanProblem};
use apollo_domain::model::ModelName;
use apollo_domain::plan::{Plan, PlanChoice, ValueRef};
use apollo_domain::task::{Task, TaskKind};
use apollo_domain::{Input, Modality, ModelInput};
use apollo_storage::StorageError;
use apollo_storage::dto::TaskInput;

use super::persist::Stored;
use super::{Classified, ClassifySubmission, Content, Submit};
use crate::admission::{Admission, NewWork};
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::live::Live;

impl Submit {
    /// Stores a Classify task owned by `owner` (the submitting token's
    /// subject; `None` with authentication disabled), with its plan from
    /// `live` stored as a revision. When it can start at once it is held by this
    /// node and handed to its [`RunsSubmitted`](super::RunsSubmitted) once stored
    /// (see [`Classified::claim`]); else it waits in the line. It ends
    /// `[app].max_wait` of `live` after its store at the latest. A staged upload
    /// is checked against what the submission expected, and left for the task to
    /// read; it is removed when no task takes it, but kept after a database
    /// timeout while the task was being stored, when it may have been.
    ///
    /// A `request_id` that `owner` used before returns that task
    /// (`existing`) when the request is the same, and fails with
    /// [`EngineError::RequestConflict`] when it isn't, or with
    /// [`EngineError::Precondition`] when that task was deleted. A submission
    /// refused for any other reason stores no task, so its `request_id` stays
    /// free.
    ///
    /// A task that has to wait takes a place under its class's limit (see
    /// [`LineCounts::accept`](crate::admission::LineCounts::accept)); a refusal
    /// there is [`EngineError::Overloaded`], and a failed store gives the place
    /// back.
    ///
    /// Once the task is being stored, dropping this future doesn't stop the
    /// store: it finishes in a task of its own, which keeps the upload for a
    /// task that lands, and hands over one that starts at once.
    pub(crate) async fn classify(
        &self, live: &Live, submission: ClassifySubmission, owner: Option<String>,
    ) -> Result<Classified, EngineError> {
        let request_hash = submission.request_hash();
        let ClassifySubmission {
            plan,
            content,
            profile,
            class,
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
                self.repeat_of(
                    TaskKind::Classify,
                    owner.as_deref(),
                    Some(request_id),
                    &request_hash,
                ),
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
        Admission::check_memory(live)?;
        self.counts.keep_fresh().await?;

        let mut task = Task::new(
            uuid::Uuid::new_v4().to_string(),
            TaskKind::Classify,
            revision,
            profile,
            owner,
        );
        task.class = class;
        task.request_id = request_id;
        task.request_hash = Some(request_hash);
        task.metadata = metadata;
        let start = self.runs.start_now(&task, &plan.model_labels());
        let accepted = self.counts.accept(NewWork::Classify {
            class,
            at_once: start.is_some(),
        });
        let stored = Stored {
            accepted: accepted.await?,
            start,
            task,
            revision: encoded,
            input: TaskInput::new(input),
            judge: None,
            upload,
        };
        self.persist(config, stored).await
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
