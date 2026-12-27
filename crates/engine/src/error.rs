//! Engine error type.

use std::io::ErrorKind as IoErrorKind;
use std::time::Duration;

use apollo_domain::subject::JudgeName;
use apollo_domain::task::TaskKind;
use apollo_domain::{ErrorKind, TaskError};
use apollo_inference::InferenceError;
use apollo_media::MediaError;

/// Which limit refused a submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overload {
    /// `[app].max_pending` interactive tasks wait already.
    Queue,
    /// The process is over `[app].max_memory`.
    Memory,
    /// `[app].max_pending_bulk` bulk tasks wait already.
    Bulk,
    /// A judge's `max_queued` tasks are already unfinished.
    Judge,
}

impl Overload {
    /// The name clients and metrics see (`queue`, `memory`, `bulk`,
    /// `judge`).
    pub fn as_str(self) -> &'static str {
        match self {
            Overload::Queue => "queue",
            Overload::Memory => "memory",
            Overload::Bulk => "bulk",
            Overload::Judge => "judge",
        }
    }
}

/// What this machine couldn't do, as opposed to an input that is bad (see
/// [`EngineError::machine_fault`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineFault {
    /// CUDA or Metal failed, or has no memory left.
    Device,
    /// A model's weights don't download or load, or take too long to.
    Load,
    /// A model panicked.
    Panic,
    /// A model gave a score that isn't finite.
    NonFinite,
    /// A model took longer than its `timeout`.
    TooSlow,
    /// The temp file of a download can't be written.
    Disk,
    /// `ffmpeg` or `ffprobe` can't be started.
    Tool,
}

impl MachineFault {
    /// The fault behind a model's error: `Device`, or none that the error
    /// itself tells.
    pub(crate) fn from_inference(error: &InferenceError) -> Option<Self> {
        let device = match error {
            InferenceError::Device(_) => true,
            InferenceError::Candle(error) => Self::is_device_error(error),
            _ => false,
        };
        device.then_some(Self::Device)
    }

    /// Whether `error`, or one it wraps, came from CUDA or Metal.
    fn is_device_error(error: &candle_core::Error) -> bool {
        use candle_core::Error;
        match error {
            Error::Cuda(_) | Error::Metal(_) => true,
            Error::Context { inner, .. }
            | Error::WithPath { inner, .. }
            | Error::WithBacktrace { inner, .. } => Self::is_device_error(inner),
            Error::WrappedContext { wrapped, .. } => {
                wrapped.is::<candle_core::MetalError>()
                    || wrapped
                        .downcast_ref::<Error>()
                        .is_some_and(Self::is_device_error)
            }
            _ => false,
        }
    }

    /// `Disk` for an error of a disk that is full, read-only or closed to
    /// Apollo.
    fn from_disk(kind: IoErrorKind) -> Option<Self> {
        matches!(
            kind,
            IoErrorKind::StorageFull
                | IoErrorKind::QuotaExceeded
                | IoErrorKind::ReadOnlyFilesystem
                | IoErrorKind::PermissionDenied
                | IoErrorKind::OutOfMemory
        )
        .then_some(Self::Disk)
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
    #[error("inference error: {message}")]
    Inference {
        message: String,
        fault: Option<MachineFault>,
    },

    /// The model's weights could not be loaded (download, parse, or a panic
    /// while loading).
    #[error("model unavailable: {message}")]
    ModelUnavailable {
        message: String,
        fault: Option<MachineFault>,
    },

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

    /// A model took longer than its `timeout`.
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

    /// A failure around a model that says nothing about this machine.
    pub(crate) fn inference(message: impl Into<String>) -> Self {
        Self::Inference {
            message: message.into(),
            fault: None,
        }
    }

    /// A model's own error, with the fault it tells.
    pub(crate) fn from_inference(error: &InferenceError) -> Self {
        Self::Inference {
            message: error.to_string(),
            fault: MachineFault::from_inference(error),
        }
    }

    /// The model can't answer, for a reason that isn't this machine's.
    pub(crate) fn model_unavailable(message: impl Into<String>) -> Self {
        Self::ModelUnavailable {
            message: message.into(),
            fault: None,
        }
    }

    /// The model can't answer because of `fault`.
    pub(crate) fn model_fault(message: impl Into<String>, fault: MachineFault) -> Self {
        Self::ModelUnavailable {
            message: message.into(),
            fault: Some(fault),
        }
    }

    /// Model `label`'s weights did not load within `limit`.
    pub(crate) fn load_timed_out(label: &str, limit: Duration) -> Self {
        Self::model_fault(
            format!("model '{label}' did not load within {}s", limit.as_secs()),
            MachineFault::Load,
        )
    }

    /// The error for a list that isn't in the database.
    pub(crate) fn missing_list(name: &str) -> Self {
        Self::Blocklist(format!(
            "blocklist '{name}' does not exist in the database (create it first)"
        ))
    }

    /// Refused: `[app].max_pending` (`limit`) interactive tasks wait.
    pub(crate) fn queue_full(waiting: usize, limit: usize) -> Self {
        Self::Overloaded {
            reason: Overload::Queue,
            message: format!("queue full ({waiting} items waiting, limit {limit})"),
        }
    }

    /// Refused: `limit` bulk tasks wait.
    pub(crate) fn bulk_queue_full(waiting: usize, limit: usize) -> Self {
        Self::Overloaded {
            reason: Overload::Bulk,
            message: format!("bulk queue full ({waiting} bulk tasks waiting, limit {limit})"),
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

    /// What this machine couldn't do, when that is why the work failed. None
    /// when the input or the config is to blame, or when the error doesn't
    /// tell.
    pub fn machine_fault(&self) -> Option<MachineFault> {
        match self {
            EngineError::Inference { fault, .. } | EngineError::ModelUnavailable { fault, .. } => {
                *fault
            }
            EngineError::Timeout(_) => Some(MachineFault::TooSlow),
            EngineError::Media(MediaError::Spawn { .. }) => Some(MachineFault::Tool),
            EngineError::Media(error) => error.local_fault().and_then(MachineFault::from_disk),
            _ => None,
        }
    }

    /// Whether the database didn't answer in time (it may be unreachable).
    pub fn is_storage_timeout(&self) -> bool {
        matches!(
            self,
            EngineError::Storage(apollo_storage::StorageError::Timeout(_))
        )
    }

    /// Whether the database gave no answer, in time or at all: a write it was
    /// asked for may have landed, or may still land.
    pub fn is_storage_unanswered(&self) -> bool {
        self.is_storage_timeout()
            || matches!(
                self,
                EngineError::Storage(apollo_storage::StorageError::Unanswered(_))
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
            EngineError::Inference { .. }
            | EngineError::ModelUnavailable { .. }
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
            EngineError::Inference { .. } => ErrorKind::Inference,
            EngineError::Timeout(_) => ErrorKind::Timeout,
            EngineError::ModelUnavailable { .. } | EngineError::WorkerGone => {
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

#[cfg(test)]
mod tests {
    use std::io;

    use apollo_domain::model::{Architecture, DeviceSpec};
    use apollo_inference::{DeviceOrigin, DeviceRule};
    use candle_core::Error as CandleError;

    use super::*;

    fn cuda() -> CandleError {
        CandleError::Cuda(Box::new(io::Error::other("out of memory")))
    }

    fn metal() -> candle_core::MetalError {
        "no buffer".to_string().into()
    }

    fn shape() -> CandleError {
        CandleError::OnlySingleDimension {
            op: "squeeze",
            dims: vec![1, 2],
        }
    }

    /// `error` inside each wrapper of candle, and inside all of them.
    fn wrapped(error: fn() -> CandleError) -> Vec<CandleError> {
        let backtrace = |inner| CandleError::WithBacktrace {
            inner: Box::new(inner),
            backtrace: Box::new(std::backtrace::Backtrace::force_capture()),
        };
        let in_context = |inner| CandleError::WrappedContext {
            wrapped: Box::new(inner),
            context: "a layer".into(),
        };
        vec![
            error(),
            error().context("a layer"),
            error().with_path("weights"),
            backtrace(error()),
            in_context(error()),
            backtrace(in_context(error().context("a layer").with_path("weights"))),
        ]
    }

    fn device_error() -> InferenceError {
        DeviceRule::for_architecture(Architecture::Vit)
            .open("faces", DeviceSpec::Metal(99), DeviceOrigin::Model)
            .unwrap_err()
    }

    fn writing_temp(kind: io::ErrorKind) -> MediaError {
        MediaError::Io {
            message: "writing \"input\": failed".into(),
            kind,
            writing_temp: true,
        }
    }

    fn reading(kind: io::ErrorKind) -> MediaError {
        MediaError::Io {
            message: "reading \"a.png\": failed".into(),
            kind,
            writing_temp: false,
        }
    }

    fn all_failed(transient: bool, local_fault: Option<io::ErrorKind>) -> MediaError {
        MediaError::AllSourcesFailed {
            input: "a".into(),
            errors: vec!["main <a>: x".into(), "fallback <b>: y".into()],
            transient,
            too_large: !transient,
            local_fault,
        }
    }

    fn spawn(kind: io::ErrorKind) -> MediaError {
        MediaError::Spawn {
            program: "ffmpeg",
            source: io::Error::new(kind, "no"),
        }
    }

    /// The faults a worker gives (a failed load, a panic, a score that isn't
    /// finite) start as real failures in `workers/tests.rs`.
    #[test]
    fn every_machine_fault_is_found_from_the_error_it_starts_as() {
        use MachineFault::*;
        let model = |error: CandleError| EngineError::from_inference(&error.into());
        let mut rows: Vec<(EngineError, Option<MachineFault>)> = Vec::new();
        for error in wrapped(cuda)
            .into_iter()
            .chain(wrapped(|| metal().into()))
            .chain([CandleError::WrappedContext {
                wrapped: Box::new(metal()),
                context: "a layer".into(),
            }])
        {
            rows.push((model(error), Some(Device)));
        }
        rows.push((EngineError::from_inference(&device_error()), Some(Device)));
        rows.push((
            EngineError::load_timed_out("faces", Duration::from_secs(5)),
            Some(Load),
        ));
        for fault in [Load, Panic, NonFinite] {
            rows.push((EngineError::model_fault("x", fault), Some(fault)));
            let failed = EngineError::Inference {
                message: "x".into(),
                fault: Some(fault),
            };
            rows.push((failed, Some(fault)));
        }
        rows.push((
            EngineError::Timeout("model timed out".into()),
            Some(TooSlow),
        ));
        for kind in [
            io::ErrorKind::StorageFull,
            io::ErrorKind::QuotaExceeded,
            io::ErrorKind::ReadOnlyFilesystem,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::OutOfMemory,
        ] {
            rows.push((writing_temp(kind).into(), Some(Disk)));
            rows.push((all_failed(true, Some(kind)).into(), Some(Disk)));
            // The same error on a file of the caller.
            rows.push((reading(kind).into(), None));
        }
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::WouldBlock] {
            rows.push((spawn(kind).into(), Some(Tool)));
        }
        for error in wrapped(shape) {
            rows.push((model(error), None));
        }
        for error in [
            EngineError::from_inference(&InferenceError::Preprocess("x".into())),
            EngineError::inference("x"),
            EngineError::model_unavailable("its blocklist hasn't loaded"),
            EngineError::UnknownModel("faces".into()),
            EngineError::Incompatible("too long".into()),
            EngineError::Cancelled,
            all_failed(true, None).into(),
            writing_temp(io::ErrorKind::Interrupted).into(),
            MediaError::TooLarge("x".into()).into(),
            MediaError::Decode("x".into()).into(),
            MediaError::Ffmpeg("x".into()).into(),
            MediaError::Http("x".into()).into(),
        ] {
            rows.push((error, None));
        }
        for (error, want) in rows {
            assert_eq!(error.machine_fault(), want, "{error}");
        }
    }

    /// The fault an error carries changes neither its text, nor its stored
    /// kind, nor whether it is tried again.
    #[test]
    fn an_error_with_a_fault_reads_and_retries_as_it_did() {
        use ErrorKind::{Decode, Fetch, Inference, Internal, ModelUnavailable, Timeout};
        let unavailable = || EngineError::model_unavailable("model 'a' is gone");
        let load_fault = || EngineError::model_fault("model 'a' is gone", MachineFault::Load);
        let gone = "model unavailable: model 'a' is gone";
        // The error, its text, its kind from a fetch and from a model, and
        // whether it is tried again.
        let rows: Vec<(EngineError, &str, ErrorKind, ErrorKind, bool)> = vec![
            (
                EngineError::inference("boom"),
                "inference error: boom",
                Internal,
                Inference,
                true,
            ),
            (
                EngineError::from_inference(&cuda().into()),
                "inference error: candle error: out of memory",
                Internal,
                Inference,
                true,
            ),
            (
                EngineError::from_inference(&CandleError::from(metal()).into()),
                "inference error: candle error: Metal error no buffer",
                Internal,
                Inference,
                true,
            ),
            (unavailable(), gone, Internal, ModelUnavailable, true),
            (load_fault(), gone, Internal, ModelUnavailable, true),
            (
                EngineError::load_timed_out("a", Duration::from_secs(600)),
                "model unavailable: model 'a' did not load within 600s",
                Internal,
                ModelUnavailable,
                true,
            ),
            (
                EngineError::Timeout("model 'a' timed out classifying text".into()),
                "model 'a' timed out classifying text",
                Timeout,
                Timeout,
                true,
            ),
            (
                writing_temp(io::ErrorKind::StorageFull).into(),
                "media error: io error: writing \"input\": failed",
                Fetch,
                Fetch,
                true,
            ),
            (
                reading(io::ErrorKind::PermissionDenied).into(),
                "media error: io error: reading \"a.png\": failed",
                Fetch,
                Fetch,
                true,
            ),
            (
                all_failed(true, Some(io::ErrorKind::StorageFull)).into(),
                "media error: all sources failed for 'a': main <a>: x; fallback <b>: y",
                Fetch,
                Fetch,
                true,
            ),
            (
                all_failed(false, None).into(),
                "media error: all sources failed for 'a': main <a>: x; fallback <b>: y",
                Decode,
                Decode,
                false,
            ),
            (
                spawn(io::ErrorKind::NotFound).into(),
                "media error: could not start ffmpeg: no",
                Internal,
                Internal,
                false,
            ),
            (
                spawn(io::ErrorKind::WouldBlock).into(),
                "media error: could not start ffmpeg: no",
                Internal,
                Internal,
                true,
            ),
        ];
        for (error, text, fetch, model, transient) in rows {
            assert_eq!(error.to_string(), text);
            assert_eq!(
                error.to_fetch_error(),
                TaskError::new(fetch, text),
                "{text}"
            );
            assert_eq!(
                error.to_model_error(),
                TaskError::new(model, text),
                "{text}"
            );
            assert_eq!(error.is_transient(), transient, "{text}");
        }
    }
}
