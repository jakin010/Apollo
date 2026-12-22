//! Engine error type.

use std::time::Duration;

use apollo_domain::subject::JudgeName;
use apollo_domain::task::TaskKind;
use apollo_domain::{ErrorKind, TaskError};
use apollo_media::MediaError;

/// Which limit refused a submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overload {
    /// `[app].max_pending` interactive tasks are already in flight.
    Queue,
    /// The process is over `[app].max_memory`.
    Memory,
    /// A model's `max_pending` interactive tasks are already in flight.
    Model,
    /// The limit on bulk tasks in flight is reached.
    Bulk,
    /// A judge's `max_queued` tasks are already unfinished here.
    Judge,
}

impl Overload {
    /// The name clients and metrics see (`queue`, `memory`, `model`,
    /// `bulk`, `judge`).
    pub fn as_str(self) -> &'static str {
        match self {
            Overload::Queue => "queue",
            Overload::Memory => "memory",
            Overload::Model => "model",
            Overload::Bulk => "bulk",
            Overload::Judge => "judge",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("storage error: {0}")]
    Storage(#[from] apollo_storage::StorageError),

    #[error("media error: {0}")]
    Media(#[from] apollo_media::MediaError),

    /// A stringified inference failure. Kept as `String` rather than
    /// `#[from] InferenceError` because one failure is fanned out to every waiter
    /// in a batch (so the payload must be cheaply cloneable) and `InferenceError`
    /// is not `Clone`.
    #[error("inference error: {0}")]
    Inference(String),

    /// The model's weights could not be loaded (download, parse, or a panic
    /// while loading).
    #[error("model unavailable: {0}")]
    ModelUnavailable(String),

    #[error("unknown or disabled model '{0}'")]
    UnknownModel(String),

    #[error("incompatible input/model: {0}")]
    Incompatible(String),

    #[error("unknown task '{0}'")]
    UnknownTask(String),

    /// A source of a subject that isn't stored or that the caller may not
    /// use; the two read the same.
    #[error("{0}")]
    UnknownSource(String),

    #[error("judge `{0}` is not configured")]
    UnknownJudge(JudgeName),

    /// A judge can't judge for now (say, a blocklist it needs isn't loaded).
    #[error("judge unavailable: {0}")]
    JudgeUnavailable(String),

    /// Refused for capacity, before anything was stored, so the same request
    /// may be sent to another instance.
    #[error("overloaded: {message}")]
    Overloaded { reason: Overload, message: String },

    #[error("cancelled")]
    Cancelled,

    #[error("configuration error: {0}")]
    Config(String),

    #[error("{0}")]
    Timeout(String),

    #[error("model worker unavailable")]
    WorkerGone,

    #[error("background task failed: {0}")]
    Join(String),

    #[error("engine is shutting down")]
    ShuttingDown,

    /// A blocklist call for a list no model of this instance matches against
    /// (`hash_source = "database"` and this `list`).
    #[error("no model here matches against blocklist '{0}'")]
    UnknownList(String),

    /// A blocklist couldn't be brought up to the database's (see
    /// `blocklist`): missing from it, another list by that name, or behind.
    #[error("blocklist: {0}")]
    Blocklist(String),

    /// A blocklist write would take the list past `[blocklist].max_entries`.
    #[error("{0}")]
    ListFull(String),

    /// A request refused for what it asked, before anything was written
    /// (say, a blocklist write from a task naming a hash the task doesn't
    /// have).
    #[error("{0}")]
    Invalid(String),

    /// A request refused for the state of what it is about, before anything
    /// was written (say, a blocklist write from a task that hasn't finished).
    #[error("{0}")]
    Precondition(String),

    #[error("plan `{0}` is not configured")]
    UnknownPlan(String),

    /// A plan a `stop_if` check disabled when its model's labels arrived.
    #[error("plan `{}` is disabled: {}", .0.plan, .0.problem)]
    PlanDisabled(apollo_config::PlanError),

    /// A repeat of a `request_id` whose task, of `kind`, was made from another
    /// request.
    #[error("request_id `{request_id}` belongs to a {} task with other content", .kind.as_str())]
    RequestConflict { request_id: String, kind: TaskKind },

    /// An upload whose size or BLAKE3 is not what the request expected.
    #[error("{0}")]
    UploadMismatch(String),

    /// Staging an upload failed: the folder or the file.
    #[error("upload: {0}")]
    Upload(String),
}

impl EngineError {
    pub(crate) fn audio_unsupported() -> Self {
        Self::Incompatible("audio inputs are not supported yet".into())
    }

    /// Model `label`'s weights did not load within `limit`.
    pub(crate) fn load_timed_out(label: &str, limit: Duration) -> Self {
        Self::ModelUnavailable(format!(
            "model '{label}' did not load within {}s",
            limit.as_secs()
        ))
    }

    /// The error for a list that isn't in the database.
    pub(crate) fn missing_list(name: &str) -> Self {
        Self::Blocklist(format!(
            "blocklist '{name}' does not exist in the database (create it first)"
        ))
    }

    /// Refused: `[app].max_pending` (`limit`) inputs are in flight.
    pub(crate) fn queue_full(in_flight: usize, limit: usize) -> Self {
        Self::Overloaded {
            reason: Overload::Queue,
            message: format!("queue full ({in_flight} items in flight, limit {limit})"),
        }
    }

    /// Refused: `limit` bulk tasks are in flight.
    pub(crate) fn bulk_queue_full(in_flight: usize, limit: usize) -> Self {
        Self::Overloaded {
            reason: Overload::Bulk,
            message: format!("bulk queue full ({in_flight} bulk tasks in flight, limit {limit})"),
        }
    }

    /// Refused: the judge has `limit` tasks unfinished here, or more.
    pub(crate) fn judge_full(judge: &JudgeName, unfinished: usize, limit: usize) -> Self {
        Self::Overloaded {
            reason: Overload::Judge,
            message: format!(
                "judge `{judge}` is full ({unfinished} tasks unfinished, limit {limit})"
            ),
        }
    }

    /// Whether the database didn't answer in time (it may be unreachable).
    pub fn is_storage_timeout(&self) -> bool {
        matches!(
            self,
            EngineError::Storage(apollo_storage::StorageError::Timeout(_))
        )
    }

    /// Whether retrying the same work could plausibly succeed. Input that was
    /// refused or could not be decoded, and configuration mismatches, are final.
    pub(crate) fn is_transient(&self) -> bool {
        match self {
            EngineError::Media(e) => e.is_transient(),
            // A missing blocklist or a refused write stays that way.
            EngineError::Storage(e) => !matches!(
                e,
                apollo_storage::StorageError::NoSuchList(_)
                    | apollo_storage::StorageError::Invalid(_)
            ),
            EngineError::Inference(_)
            | EngineError::ModelUnavailable(_)
            | EngineError::Timeout(_)
            | EngineError::WorkerGone
            | EngineError::Blocklist(_)
            | EngineError::Upload(_)
            | EngineError::Join(_) => true,
            EngineError::UnknownModel(_)
            | EngineError::Incompatible(_)
            | EngineError::UnknownTask(_)
            | EngineError::UnknownSource(_)
            | EngineError::UnknownJudge(_)
            | EngineError::JudgeUnavailable(_)
            | EngineError::Overloaded { .. }
            | EngineError::Cancelled
            | EngineError::Config(_)
            | EngineError::UnknownList(_)
            | EngineError::ListFull(_)
            | EngineError::Invalid(_)
            | EngineError::Precondition(_)
            | EngineError::UnknownPlan(_)
            | EngineError::PlanDisabled(_)
            | EngineError::RequestConflict { .. }
            | EngineError::UploadMismatch(_)
            | EngineError::ShuttingDown => false,
        }
    }

    /// The client-facing error for a failure while fetching / decoding the input.
    pub(crate) fn to_fetch_error(&self) -> TaskError {
        let kind = match self {
            EngineError::Media(e) if e.is_content_error() => ErrorKind::Decode,
            EngineError::Media(MediaError::Timeout { .. }) => ErrorKind::Timeout,
            EngineError::Media(MediaError::Spawn { .. }) => ErrorKind::Internal,
            EngineError::Media(_) => ErrorKind::Fetch,
            // Fetched, but its content was rejected (e.g. a video over the
            // duration limit or a frame over the pixel cap).
            EngineError::Incompatible(_) => ErrorKind::Decode,
            EngineError::Timeout(_) => ErrorKind::Timeout,
            EngineError::Cancelled => ErrorKind::Cancelled,
            _ => ErrorKind::Internal,
        };
        TaskError::new(kind, self.to_string())
    }

    /// The client-facing error for a failure while running a model.
    pub(crate) fn to_model_error(&self) -> TaskError {
        let kind = match self {
            EngineError::Inference(_) => ErrorKind::Inference,
            EngineError::Timeout(_) => ErrorKind::Timeout,
            EngineError::ModelUnavailable(_) | EngineError::WorkerGone => {
                ErrorKind::ModelUnavailable
            }
            EngineError::Cancelled => ErrorKind::Cancelled,
            // Frame extraction / probing failed mid-scan: the content is the issue.
            EngineError::Media(e) if e.is_content_error() => ErrorKind::Decode,
            EngineError::Media(MediaError::Timeout { .. }) => ErrorKind::Timeout,
            EngineError::Media(MediaError::Spawn { .. }) => ErrorKind::Internal,
            EngineError::Media(_) => ErrorKind::Fetch,
            _ => ErrorKind::Internal,
        };
        TaskError::new(kind, self.to_string())
    }
}
