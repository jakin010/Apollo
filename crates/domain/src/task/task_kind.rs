use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// What a task does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TaskKind {
    /// One plan over one input.
    Classify,
    /// One judge over one subject.
    Judge,
}

impl TaskKind {
    /// The stable lowercase token used to persist this kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Classify => "classify",
            Self::Judge => "judge",
        }
    }
}

impl FromStr for TaskKind {
    type Err = ParseTaskKindError;

    fn from_str(s: &str) -> Result<Self, ParseTaskKindError> {
        match s {
            "classify" => Ok(Self::Classify),
            "judge" => Ok(Self::Judge),
            _ => Err(ParseTaskKindError(s.to_string())),
        }
    }
}

/// The text is not a task kind token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseTaskKindError(String);

impl fmt::Display for ParseTaskKindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "task kind `{}` is unknown", self.0)
    }
}

impl std::error::Error for ParseTaskKindError {}
