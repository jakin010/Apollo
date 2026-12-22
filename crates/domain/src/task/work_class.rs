use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Which tasks go first when many wait.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkClass {
    #[default]
    Interactive,
    /// Work that can wait. Every Judge task is bulk.
    Bulk,
}

impl WorkClass {
    /// The stable lowercase token used to persist this class.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Bulk => "bulk",
        }
    }
}

impl FromStr for WorkClass {
    type Err = ParseWorkClassError;

    fn from_str(s: &str) -> Result<Self, ParseWorkClassError> {
        match s {
            "interactive" => Ok(Self::Interactive),
            "bulk" => Ok(Self::Bulk),
            _ => Err(ParseWorkClassError(s.to_string())),
        }
    }
}

/// The text is not a work class token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseWorkClassError(String);

impl fmt::Display for ParseWorkClassError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "work class `{}` is unknown", self.0)
    }
}

impl std::error::Error for ParseWorkClassError {}
