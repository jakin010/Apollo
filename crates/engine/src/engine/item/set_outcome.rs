use apollo_domain::{ModelResult, TaskError};

/// How one model of a parallel set ended.
pub(super) enum SetOutcome {
    /// Done (or served from cache); already persisted.
    Finished(ModelResult),
    /// Failed; already persisted. `transient` failures may be retried.
    Failed {
        result: ModelResult,
        transient: bool,
    },
    /// Its result could not be stored. Retried like a transient failure; the
    /// item never finishes as if the result were stored.
    Unstored(TaskError),
    /// The task was cancelled mid-run.
    Cancelled,
}
