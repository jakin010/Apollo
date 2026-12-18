use serde::{Deserialize, Serialize};

/// The idempotency key of a submission: a repeat with the same key returns
/// the task it made, and a repeat with other content fails.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RequestKey {
    /// The submitter's subject; `None` with authentication disabled.
    pub owner: Option<String>,
    pub request_id: String,
}

impl RequestKey {
    pub fn new(owner: Option<String>, request_id: impl Into<String>) -> Self {
        Self {
            owner,
            request_id: request_id.into(),
        }
    }
}
