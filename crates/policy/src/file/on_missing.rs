use serde::{Deserialize, Serialize};

/// What a judgement does when a result it needs is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnMissing {
    #[default]
    Fail,
    /// Judge what is there, and count the rest as unread.
    Partial,
}
