use apollo_domain::TaskError;

use crate::error::Result;

pub(crate) trait TaskErrorExt: Sized {
    /// The JSON stored in an `error` column.
    fn to_json(&self) -> Result<String>;

    /// A stored `error` column read back: a custom (uncategorized) error if
    /// the column is not valid JSON.
    fn from_stored(raw: String) -> Self;
}

impl TaskErrorExt for TaskError {
    fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    fn from_stored(raw: String) -> Self {
        serde_json::from_str(&raw).unwrap_or_else(|_| Self::custom(raw))
    }
}
