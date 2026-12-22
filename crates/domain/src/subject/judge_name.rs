use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::identity::{Name, ParseNameError};

/// The name of a configured judge (`[judges.<name>]`): 1 to 64 letters, digits,
/// `.`, `_` or `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct JudgeName(Name);

impl JudgeName {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for JudgeName {
    type Err = ParseJudgeNameError;

    fn from_str(s: &str) -> Result<Self, ParseJudgeNameError> {
        s.parse().map(Self).map_err(|reason| ParseJudgeNameError {
            value: s.to_string(),
            reason,
        })
    }
}

impl TryFrom<String> for JudgeName {
    type Error = ParseJudgeNameError;

    fn try_from(s: String) -> Result<Self, ParseJudgeNameError> {
        s.parse()
    }
}

impl From<JudgeName> for String {
    fn from(name: JudgeName) -> String {
        name.as_str().to_string()
    }
}

impl fmt::Display for JudgeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not a judge name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseJudgeNameError {
    value: String,
    reason: ParseNameError,
}

impl fmt::Display for ParseJudgeNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "judge name `{}` is invalid: {}", self.value, self.reason)
    }
}

impl std::error::Error for ParseJudgeNameError {}
