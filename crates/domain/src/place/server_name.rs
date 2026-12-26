use std::fmt;
use std::str::FromStr;

use crate::identity::{Name, ParseNameError};

/// The words a [`Place`](super::Place) and a [`RunOn`](super::RunOn) are
/// written with.
const RESERVED: [&str; 4] = ["main", "any", "prefer", "only"];

/// The name of a place or of a server: 1 to 64 letters, digits, `.`, `_` or
/// `-`, and none of `main`, `any`, `prefer` and `only`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServerName(Name);

impl ServerName {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for ServerName {
    type Err = ParseServerNameError;

    fn from_str(s: &str) -> Result<Self, ParseServerNameError> {
        let refused = |reason| ParseServerNameError {
            value: s.to_string(),
            reason,
        };
        if RESERVED.contains(&s) {
            return Err(refused(None));
        }
        s.parse().map(Self).map_err(|reason| refused(Some(reason)))
    }
}

impl fmt::Display for ServerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not the name of a place or server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseServerNameError {
    value: String,
    /// `None` for a reserved word.
    reason: Option<ParseNameError>,
}

impl fmt::Display for ParseServerNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "place or server name `{}` is invalid: ", self.value)?;
        match self.reason {
            Some(reason) => reason.fmt(f),
            None => f.write_str("`main`, `any`, `prefer` and `only` are reserved"),
        }
    }
}

impl std::error::Error for ParseServerNameError {}
