use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::{ParseServerNameError, ServerName};

/// Where the next unfinished stage of a task may run. Its text is stored:
/// `any`, `main`, `prefer:<name>` or `only:<name>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Place {
    #[default]
    Any,
    /// Any main, and no helper.
    Main,
    /// There while it has room, else on a main.
    Prefer(ServerName),
    Only(ServerName),
}

impl Place {
    /// The place or server it names.
    pub fn name(&self) -> Option<&ServerName> {
        match self {
            Self::Any | Self::Main => None,
            Self::Prefer(name) | Self::Only(name) => Some(name),
        }
    }
}

impl FromStr for Place {
    type Err = ParsePlaceError;

    fn from_str(s: &str) -> Result<Self, ParsePlaceError> {
        let refused = |reason| ParsePlaceError {
            value: s.to_string(),
            reason,
        };
        match s.split_once(':') {
            None if s == "any" => Ok(Self::Any),
            None if s == "main" => Ok(Self::Main),
            Some(("prefer", name)) => name.parse().map(Self::Prefer).map_err(Some),
            Some(("only", name)) => name.parse().map(Self::Only).map_err(Some),
            _ => Err(None),
        }
        .map_err(refused)
    }
}

impl TryFrom<String> for Place {
    type Error = ParsePlaceError;

    fn try_from(s: String) -> Result<Self, ParsePlaceError> {
        s.parse()
    }
}

impl From<Place> for String {
    fn from(place: Place) -> String {
        place.to_string()
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => f.write_str("any"),
            Self::Main => f.write_str("main"),
            Self::Prefer(name) => write!(f, "prefer:{name}"),
            Self::Only(name) => write!(f, "only:{name}"),
        }
    }
}

/// The text is not a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsePlaceError {
    value: String,
    /// What is wrong with the name in it.
    reason: Option<ParseServerNameError>,
}

impl fmt::Display for ParsePlaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "place `{}` is invalid: ", self.value)?;
        match &self.reason {
            Some(reason) => reason.fmt(f),
            None => f.write_str("use `any`, `main`, `prefer:<name>` or `only:<name>`"),
        }
    }
}

impl std::error::Error for ParsePlaceError {}
