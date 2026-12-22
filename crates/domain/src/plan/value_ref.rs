use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::{ParseStepNameError, StepName};

pub(super) const INPUT: &str = "input";
pub(super) const INPUT_AUDIO: &str = "input_audio";

/// What a step reads: the task's input, its audio track, or the output of an
/// earlier step. Written as `"input"`, `"input_audio"` or the step's name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ValueRef {
    Input,
    /// Not read by any model yet.
    InputAudio,
    Output(StepName),
}

impl FromStr for ValueRef {
    type Err = ParseStepNameError;

    fn from_str(s: &str) -> Result<Self, ParseStepNameError> {
        match s {
            INPUT => Ok(Self::Input),
            INPUT_AUDIO => Ok(Self::InputAudio),
            step => step.parse().map(Self::Output),
        }
    }
}

impl TryFrom<String> for ValueRef {
    type Error = ParseStepNameError;

    fn try_from(s: String) -> Result<Self, ParseStepNameError> {
        s.parse()
    }
}

impl From<ValueRef> for String {
    fn from(value: ValueRef) -> String {
        value.to_string()
    }
}

impl fmt::Display for ValueRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input => f.write_str(INPUT),
            Self::InputAudio => f.write_str(INPUT_AUDIO),
            Self::Output(step) => f.write_str(step.as_str()),
        }
    }
}
