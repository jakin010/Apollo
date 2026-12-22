use std::fmt;

use serde::{Deserialize, Serialize};

use super::{ParseSkipReasonError, ParseStateError, SkipReason};

/// Lifecycle state of one step over one unit.
///
/// Persisted in two columns: the state token ([`StepState::as_str`]) and,
/// for a skipped step only, its reason ([`StepState::skip_reason`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepState {
    Queued,
    Running,
    /// Finished with a value.
    Done,
    Failed,
    Skipped(SkipReason),
    /// Not finished because the task was cancelled.
    Cancelled,
}

impl StepState {
    /// Reads the two persisted columns back: a `skipped` state needs a skip
    /// reason, and any other state must have none.
    pub fn from_tokens(
        state: &str, skip_reason: Option<&str>,
    ) -> Result<Self, ParseStepStateError> {
        let parsed = match state {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "skipped" => {
                let reason = skip_reason.ok_or(ParseStepStateError::MissingSkipReason)?;
                return Ok(Self::Skipped(reason.parse()?));
            }
            _ => return Err(ParseStateError::new("step", state).into()),
        };
        match skip_reason {
            None => Ok(parsed),
            Some(reason) => Err(ParseStepStateError::UnexpectedSkipReason {
                state: parsed.as_str(),
                skip_reason: reason.to_string(),
            }),
        }
    }

    /// The stable lowercase token used to persist this state.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped(_) => "skipped",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn skip_reason(&self) -> Option<&SkipReason> {
        match self {
            Self::Skipped(reason) => Some(reason),
            _ => None,
        }
    }

    /// Whether the step will not change any more: done, failed, skipped or
    /// cancelled.
    pub fn is_finished(&self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// The persisted columns are not a step state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseStepStateError {
    State(ParseStateError),
    SkipReason(ParseSkipReasonError),
    /// A `skipped` state without its reason.
    MissingSkipReason,
    /// A state other than `skipped` with a reason.
    UnexpectedSkipReason {
        state: &'static str,
        skip_reason: String,
    },
}

impl From<ParseStateError> for ParseStepStateError {
    fn from(error: ParseStateError) -> Self {
        Self::State(error)
    }
}

impl From<ParseSkipReasonError> for ParseStepStateError {
    fn from(error: ParseSkipReasonError) -> Self {
        Self::SkipReason(error)
    }
}

impl fmt::Display for ParseStepStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State(error) => error.fmt(f),
            Self::SkipReason(error) => error.fmt(f),
            Self::MissingSkipReason => f.write_str("step state `skipped` has no skip reason"),
            Self::UnexpectedSkipReason { state, skip_reason } => write!(
                f,
                "step state `{state}` has a skip reason `{skip_reason}`; only `skipped` may"
            ),
        }
    }
}

impl std::error::Error for ParseStepStateError {}
