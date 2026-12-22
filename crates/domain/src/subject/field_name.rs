use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::identity::{Name, ParseNameError};

/// The name of a subject's field, as the policy declares it: 1 to 64 letters,
/// digits, `.`, `_` or `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FieldName(Name);

impl FieldName {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl FromStr for FieldName {
    type Err = ParseFieldNameError;

    fn from_str(s: &str) -> Result<Self, ParseFieldNameError> {
        s.parse().map(Self).map_err(|reason| ParseFieldNameError {
            value: s.to_string(),
            reason,
        })
    }
}

impl TryFrom<String> for FieldName {
    type Error = ParseFieldNameError;

    fn try_from(s: String) -> Result<Self, ParseFieldNameError> {
        s.parse()
    }
}

impl From<FieldName> for String {
    fn from(name: FieldName) -> String {
        name.as_str().to_string()
    }
}

impl fmt::Display for FieldName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not a field name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseFieldNameError {
    value: String,
    reason: ParseNameError,
}

impl fmt::Display for ParseFieldNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "field name `{}` is invalid: {}", self.value, self.reason)
    }
}

impl std::error::Error for ParseFieldNameError {}
