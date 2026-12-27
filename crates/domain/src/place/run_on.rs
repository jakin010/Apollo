use std::fmt;
use std::str::FromStr;

use super::{ParseServerNameError, ServerName};

/// Where a request wants its task to run. Its text is stored:
/// `prefer:<name>`, `only:<name>` or `only:main`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RunOn {
    Prefer(ServerName),
    Only(ServerName),
    /// On any main, and no helper.
    OnlyMain,
}

impl FromStr for RunOn {
    type Err = ParseRunOnError;

    fn from_str(s: &str) -> Result<Self, ParseRunOnError> {
        let refused = |reason| ParseRunOnError {
            value: s.to_string(),
            reason,
        };
        match s.split_once(':') {
            Some(("only", "main")) => Ok(Self::OnlyMain),
            Some(("prefer", name)) => name.parse().map(Self::Prefer).map_err(Some),
            Some(("only", name)) => name.parse().map(Self::Only).map_err(Some),
            _ => Err(None),
        }
        .map_err(refused)
    }
}

impl fmt::Display for RunOn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Prefer(name) => write!(f, "prefer:{name}"),
            Self::Only(name) => write!(f, "only:{name}"),
            Self::OnlyMain => f.write_str("only:main"),
        }
    }
}

/// The text is not a rule for where to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseRunOnError {
    value: String,
    /// What is wrong with the name in it.
    reason: Option<ParseServerNameError>,
}

impl fmt::Display for ParseRunOnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`run_on` rule `{}` is invalid: ", self.value)?;
        match &self.reason {
            Some(reason) => reason.fmt(f),
            None => f.write_str("use `prefer:<name>`, `only:<name>` or `only:main`"),
        }
    }
}

impl std::error::Error for ParseRunOnError {}
