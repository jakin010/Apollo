use serde::{Deserialize, Serialize};

/// Whether a result a policy needs can be used, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadState {
    /// Made under the settings in force.
    Fresh,
    /// Not made, because an earlier step already triggered something the
    /// policy uses.
    Stopped,
    /// The model never looked at the content, or couldn't.
    NotChecked,
    /// The model's step failed.
    Failed,
    /// Made under other settings than those in force.
    Stale,
    /// There is no such result.
    Missing,
}
