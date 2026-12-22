use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 128;

/// The caller's id of a part, unique in its subject: 1 to 128 bytes without
/// control characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PartId(String);

impl PartId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PartId {
    type Error = ParsePartIdError;

    fn try_from(s: String) -> Result<Self, ParsePartIdError> {
        let valid = (1..=MAX_BYTES).contains(&s.len()) && !s.chars().any(char::is_control);
        valid.then_some(Self(s)).ok_or(ParsePartIdError)
    }
}

impl FromStr for PartId {
    type Err = ParsePartIdError;

    fn from_str(s: &str) -> Result<Self, ParsePartIdError> {
        s.to_string().try_into()
    }
}

impl From<PartId> for String {
    fn from(id: PartId) -> String {
        id.0
    }
}

impl fmt::Display for PartId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The text is not a part id. The text isn't repeated: it can have any length
/// and hold control characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsePartIdError;

impl fmt::Display for ParsePartIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "part id is invalid: use 1 to {MAX_BYTES} bytes without control characters"
        )
    }
}

impl std::error::Error for ParsePartIdError {}
