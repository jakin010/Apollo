//! Task lifecycle: `Task`, `Item`, `ModelResult`, and their state enums.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::model::Modality;
use crate::result::ModelOutput;

/// The longest a `Classify` may wait for its task (`wait_seconds`).
pub const MAX_WAIT_SECONDS: u32 = 300;

/// A content reference: a primary URL plus an optional fallback, tried only if
/// `main` cannot be fetched or decoded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Url {
    /// Local path, `file://`, or `http(s)://`.
    pub main: String,
    /// Optional backup source, used only when `main` fails.
    pub fallback: Option<String>,
}

/// A submitted input, tagged by modality. URL-bearing inputs carry a [`Url`]
/// (with optional fallback); `Text` is inline and has neither.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Input {
    Image(Url),
    Video(Url),
    /// Inline content (future).
    Text(String),
    /// (future)
    Audio(Url),
    /// Raw content bytes (inline in a request, or streamed via `ClassifyStream`)
    /// staged to a local file. `kind` selects the processing path. The file is
    /// removed once the owning task reaches a terminal state.
    Bytes {
        path: PathBuf,
        kind: MediaKind,
    },
}

/// What kind of media a byte upload is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    /// UTF-8 text.
    Text,
}

impl Input {
    /// The modality this input represents.
    pub fn modality(&self) -> Modality {
        match self {
            Input::Image(_) => Modality::Image,
            Input::Video(_) => Modality::Video,
            Input::Text(_) => Modality::Text,
            Input::Audio(_) => Modality::Audio,
            Input::Bytes { kind, .. } => match kind {
                MediaKind::Image => Modality::Image,
                MediaKind::Video => Modality::Video,
                MediaKind::Audio => Modality::Audio,
                MediaKind::Text => Modality::Text,
            },
        }
    }
}

/// Lifecycle state of a whole task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskState {
    Queued,
    Processing,
    /// Every item reached a terminal state (not necessarily success).
    Completed,
    /// Failed before any item could run.
    Failed,
    /// Cancelled by a client request before completing.
    Cancelled,
    /// Its data was removed by a client (`DeleteTask`): a tombstone keeping
    /// only the id, owner, request id and timestamps, so the request id is
    /// not run again until retention forgets it.
    Deleted,
}

/// Lifecycle state of one input within a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemState {
    Queued,
    Processing,
    /// A previous attempt failed but retries remain under the configured cap, so
    /// the item is queued to run again.
    Retrying,
    Completed,
    Failed,
    /// Cancelled by a client request before completing.
    Cancelled,
}

/// Lifecycle state of one (item, model) unit of work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelState {
    Queued,
    Processing,
    Done,
    Failed,
    /// Not run because an earlier pipeline step's gate fired.
    Skipped,
}

/// The string in a stored state column matched no known variant of that state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseStateError {
    kind: &'static str,
    value: String,
}

impl fmt::Display for ParseStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown {} state {:?}", self.kind, self.value)
    }
}

impl std::error::Error for ParseStateError {}

impl TaskState {
    /// The stable lowercase token used to persist this state.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Queued => "queued",
            TaskState::Processing => "processing",
            TaskState::Completed => "completed",
            TaskState::Failed => "failed",
            TaskState::Cancelled => "cancelled",
            TaskState::Deleted => "deleted",
        }
    }
}

impl FromStr for TaskState {
    type Err = ParseStateError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => TaskState::Queued,
            "processing" => TaskState::Processing,
            "completed" => TaskState::Completed,
            "failed" => TaskState::Failed,
            "cancelled" => TaskState::Cancelled,
            "deleted" => TaskState::Deleted,
            _ => {
                return Err(ParseStateError {
                    kind: "task",
                    value: s.to_string(),
                });
            }
        })
    }
}

impl ItemState {
    /// The stable lowercase token used to persist this state.
    pub fn as_str(self) -> &'static str {
        match self {
            ItemState::Queued => "queued",
            ItemState::Processing => "processing",
            ItemState::Retrying => "retrying",
            ItemState::Completed => "completed",
            ItemState::Failed => "failed",
            ItemState::Cancelled => "cancelled",
        }
    }
}

impl FromStr for ItemState {
    type Err = ParseStateError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => ItemState::Queued,
            "processing" => ItemState::Processing,
            "retrying" => ItemState::Retrying,
            "completed" => ItemState::Completed,
            "failed" => ItemState::Failed,
            "cancelled" => ItemState::Cancelled,
            _ => {
                return Err(ParseStateError {
                    kind: "item",
                    value: s.to_string(),
                });
            }
        })
    }
}

impl ModelState {
    /// The stable lowercase token used to persist this state.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelState::Queued => "queued",
            ModelState::Processing => "processing",
            ModelState::Done => "done",
            ModelState::Failed => "failed",
            ModelState::Skipped => "skipped",
        }
    }
}

impl FromStr for ModelState {
    type Err = ParseStateError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "queued" => ModelState::Queued,
            "processing" => ModelState::Processing,
            "done" => ModelState::Done,
            "failed" => ModelState::Failed,
            "skipped" => ModelState::Skipped,
            _ => {
                return Err(ParseStateError {
                    kind: "model",
                    value: s.to_string(),
                });
            }
        })
    }
}

/// A category for a failure, for programmatic handling by clients.
/// `Unspecified` means an uncategorized/custom error carried by its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Unspecified,
    Fetch,
    Decode,
    Inference,
    Timeout,
    Cancelled,
    ModelUnavailable,
    Internal,
}

/// A structured error attached to a failed item or model result: a machine-
/// readable `kind` plus a human-readable `message`. A custom error uses
/// `ErrorKind::Unspecified` with the text in `message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskError {
    pub kind: ErrorKind,
    pub message: String,
}

impl TaskError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    /// An uncategorized error carrying only a message.
    pub fn custom(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unspecified, message)
    }
    pub fn fetch(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Fetch, message)
    }
    pub fn inference(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Inference, message)
    }
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Cancelled, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, message)
    }
}

/// Result of running one model on one input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelResult {
    pub state: ModelState,
    /// Present only when `state == ModelState::Done`.
    pub output: Option<ModelOutput>,
    /// Present only when `state == ModelState::Failed`.
    pub error: Option<TaskError>,
    /// The label ids the model's trigger fired on for this input, sorted and
    /// distinct: worked out by the engine when the model ran, with the config
    /// it ran with, so a later change of the trigger leaves it as it was.
    /// Empty when it did not fire, and unless `state == ModelState::Done`.
    #[serde(default)]
    pub triggered_labels: Vec<u32>,
    /// From a `pdq` model, when `state == ModelState::Done`: no usable hash
    /// could be made of the input (an image below `min_quality`, or a video
    /// none of whose sampled frames reached it), so it matched nothing
    /// because it could not be checked.
    #[serde(default)]
    pub low_quality: bool,
    /// The model's config revision (`cfg1:<sha-256 hex>`, see
    /// `apollo_inference::config_revision`) in the config the run used:
    /// recorded when the result is written, when `state` is
    /// `ModelState::Done`, or `ModelState::Failed` from the model's own run.
    /// `None` otherwise, and on results from before it was recorded.
    #[serde(default)]
    pub config_revision: Option<String>,
}

impl ModelResult {
    fn of(state: ModelState, output: Option<ModelOutput>, error: Option<TaskError>) -> Self {
        Self {
            state,
            output,
            error,
            triggered_labels: Vec::new(),
            low_quality: false,
            config_revision: None,
        }
    }

    pub fn queued() -> Self {
        Self::of(ModelState::Queued, None, None)
    }

    pub fn processing() -> Self {
        Self::of(ModelState::Processing, None, None)
    }

    /// Done, with nothing triggered; the engine sets
    /// [`ModelResult::triggered_labels`] and [`ModelResult::low_quality`].
    pub fn done(output: ModelOutput) -> Self {
        Self::of(ModelState::Done, Some(output), None)
    }

    pub fn failed(error: TaskError) -> Self {
        Self::of(ModelState::Failed, None, Some(error))
    }

    pub fn skipped() -> Self {
        Self::of(ModelState::Skipped, None, None)
    }

    /// Whether the model's trigger fired on this input.
    pub fn triggered(&self) -> bool {
        !self.triggered_labels.is_empty()
    }
}

/// One input within a task: its request spec (needed to run and to resume) plus
/// per-model progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub input: Input,
    /// Model labels requested for this input. For a pipeline item these are the
    /// pipeline's step models, in execution order.
    pub models: Vec<String>,
    /// Name of the pipeline to run this item through, if any. When set, `models`
    /// runs as an ordered, gated sequence rather than as a parallel set.
    #[serde(default)]
    pub pipeline: Option<String>,
    pub state: ItemState,
    /// Per-model results, keyed by model label.
    pub results: BTreeMap<String, ModelResult>,
    /// Set on item-level failure (e.g. the input could not be fetched).
    pub error: Option<TaskError>,
    /// Times this item has been retried after a failed attempt (resets nothing;
    /// compared against `[app].max_retries`).
    #[serde(default)]
    pub retries: u32,
    /// Lowercase-hex BLAKE3 of the input the item's results came from (the
    /// fetched or uploaded bytes, or the text), once it is known.
    #[serde(default)]
    pub content_hash: Option<String>,
    /// For a pipeline item: the model whose `stop_if` gate fired, skipping
    /// the later steps. `None` otherwise.
    #[serde(default)]
    pub stopped_by: Option<String>,
    /// For a pipeline item: the revision of the pipeline's definition
    /// (`pl1:<sha-256 hex>`, see `apollo_inference::pipeline_revision`) the
    /// last run used, stored as that run starts. `None` for a plain set of
    /// models, and before a run.
    #[serde(default)]
    pub pipeline_revision: Option<String>,
}

impl Item {
    /// A queued item with no results yet.
    pub fn new(input: Input, models: Vec<String>, pipeline: Option<String>) -> Self {
        Self {
            input,
            models,
            pipeline,
            state: ItemState::Queued,
            results: BTreeMap::new(),
            error: None,
            retries: 0,
            content_hash: None,
            stopped_by: None,
            pipeline_revision: None,
        }
    }
}

/// A unit of work: one or more inputs submitted together under a single id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub state: TaskState,
    /// Aligned to the submitted inputs.
    pub items: Vec<Item>,
    /// Subject (`sub` claim) of the token that submitted the task; only that
    /// subject (or an admin) may read or cancel it. `None` when the task was
    /// submitted with authentication disabled.
    #[serde(default)]
    pub owner: Option<String>,
    /// The client's metadata, echoed back on the task and in webhooks.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// The client's idempotency key: a resubmission with the same key (by the
    /// same owner) returns this task.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Unix seconds. Set by storage when the task is created / last written /
    /// reached a terminal state; ignored when creating a task.
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
}

impl Task {
    /// A freshly submitted task: queued, with no metadata or idempotency key
    /// (set those fields directly if needed). Storage fills in the timestamps.
    pub fn new(id: impl Into<String>, items: Vec<Item>, owner: Option<String>) -> Self {
        Self {
            id: id.into(),
            state: TaskState::Queued,
            items,
            owner,
            metadata: BTreeMap::new(),
            request_id: None,
            created_at: 0,
            updated_at: 0,
            finished_at: None,
        }
    }
}
