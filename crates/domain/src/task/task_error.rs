use serde::{Deserialize, Serialize};

/// A category for a failure, for programmatic handling by clients.
/// `Unspecified` means an uncategorized/custom error carried by its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Unspecified,
    Fetch,
    Decode,
    Inference,
    Timeout,
    Cancelled,
    ModelUnavailable,
    Internal,
    /// The task's end time passed before it finished. A Judge task keeps
    /// `Timeout` for its deadline.
    WaitExpired,
}

/// A structured error attached to a failed item or model result: a machine-
/// readable `kind` plus a human-readable `message`. A custom error uses
/// `ErrorKind::Unspecified` with the text in `message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskError {
    pub kind: ErrorKind,
    pub message: String,
}

impl TaskError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    /// An uncategorized error carrying only a message.
    pub fn custom(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unspecified, message)
    }
    pub fn fetch(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Fetch, message)
    }
    pub fn inference(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Inference, message)
    }
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Cancelled, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Internal, message)
    }
}
