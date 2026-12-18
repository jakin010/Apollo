//! What tasks share: states, errors, inputs and their redacted sources.

mod input;
mod parse_state_error;
mod redacted_source;
mod task;
mod task_error;
mod task_state;
mod url;

#[cfg(test)]
mod tests;

pub use input::{Input, MediaKind};
pub use parse_state_error::ParseStateError;
pub use redacted_source::RedactedSource;
pub use task::MAX_WAIT_SECONDS;
pub use task_error::{ErrorKind, TaskError};
pub use task_state::TaskState;
pub use url::Url;
