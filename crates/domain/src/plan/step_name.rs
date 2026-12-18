use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::value_ref::{INPUT, INPUT_AUDIO};
use crate::identity::{Name, ParseNameError};

/// The name of a step within its plan: 1 to 64 letters, digits, `.`, `_` or `-`,
/// and not `input` or `input_audio`, which a step's `from` uses for the task's
/// own input.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StepName(Name);

impl StepName {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for StepName {
    type Err = ParseStepNameError;

    fn from_str(s: &str) -> Result<Self, ParseStepNameError> {
        if s == INPUT || s == INPUT_AUDIO {
            return Err(ParseStepNameError::Reserved(s.to_string()));
        }
        s.parse()
            .map(Self)
            .map_err(|reason| ParseStepNameError::Invalid {
                value: s.to_string(),
                reason,
            })
    }
}

impl TryFrom<String> for StepName {
    type Error = ParseStepNameError;

    fn try_from(s: String) -> Result<Self, ParseStepNameError> {
        s.parse()
    }
}

impl From<StepName> for String {
    fn from(name: StepName) -> String {
        name.as_str().to_string()
    }
}

impl fmt::Display for StepName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not a step name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseStepNameError {
    /// Not 1 to 64 letters, digits, `.`, `_` or `-`.
    Invalid {
        value: String,
        reason: ParseNameError,
    },
    /// `input` or `input_audio`.
    Reserved(String),
}

impl fmt::Display for ParseStepNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid { value, reason } => {
                write!(f, "step name `{value}` is invalid: {reason}")
            }
            Self::Reserved(value) => write!(
                f,
                "step name `{value}` is reserved: `from = \"{value}\"` reads the task's input"
            ),
        }
    }
}

impl std::error::Error for ParseStepNameError {}
