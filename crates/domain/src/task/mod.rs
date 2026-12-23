//! Tasks: Classify and Judge tasks, their step results, and what every task
//! shares: states, classes, errors, inputs and their redacted sources.

mod basis;
mod input;
mod parse_state_error;
mod progress;
mod redacted_source;
mod request_key;
mod run_profile;
mod skip_reason;
mod step_result;
mod step_state;
mod task;
mod task_error;
mod task_kind;
mod task_state;
mod url;
mod work_class;

#[cfg(test)]
mod tests;

pub use basis::{Basis, ParseBasisError};
pub use input::{Input, MediaKind};
pub use parse_state_error::ParseStateError;
pub use progress::Progress;
pub use redacted_source::RedactedSource;
pub use request_key::RequestKey;
pub use run_profile::{ParseRunProfileError, RunProfile};
pub use skip_reason::{ParseSkipReasonError, SkipReason};
pub use step_result::StepResult;
pub use step_state::{ParseStepStateError, StepState};
pub use task::{MAX_WAIT_SECONDS, Task};
pub use task_error::{ErrorKind, TaskError};
pub use task_kind::{ParseTaskKindError, TaskKind};
pub use task_state::TaskState;
pub use url::Url;
pub use work_class::{ParseWorkClassError, WorkClass};
