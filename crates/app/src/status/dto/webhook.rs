use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Webhook {
    pub url: String,
    /// `None` when the database did not answer in time.
    pub pending: Option<usize>,
}
