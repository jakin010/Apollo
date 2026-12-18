use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::plan::{ParseStepNameError, StepName};

const GATED: &str = "gated";

/// Why a step did not run.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SkipReason {
    /// The `stop_if` gate of step `by` fired on the same unit.
    Gated { by: StepName },
}

/// Persisted as `gated:<step>`; a step name holds no `:`.
impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gated { by } => write!(f, "{GATED}:{by}"),
        }
    }
}

impl FromStr for SkipReason {
    type Err = ParseSkipReasonError;

    fn from_str(s: &str) -> Result<Self, ParseSkipReasonError> {
        match s.split_once(':') {
            Some((GATED, step)) => step.parse().map(|by| Self::Gated { by }).map_err(|reason| {
                ParseSkipReasonError::Step {
                    value: s.to_string(),
                    reason,
                }
            }),
            _ => Err(ParseSkipReasonError::Unknown(s.to_string())),
        }
    }
}

/// The text is not a skip reason token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseSkipReasonError {
    /// Not `gated:<step>`.
    Unknown(String),
    /// `gated:` followed by text that is not a step name.
    Step {
        value: String,
        reason: ParseStepNameError,
    },
}

impl fmt::Display for ParseSkipReasonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(value) => write!(f, "skip reason `{value}` is unknown"),
            Self::Step { value, reason } => {
                write!(f, "skip reason `{value}` is invalid: {reason}")
            }
        }
    }
}

impl std::error::Error for ParseSkipReasonError {}
