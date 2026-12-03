use async_trait::async_trait;

use crate::dto::TaskEvent;

/// An error from a webhook delivery attempt.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WebhookError(pub String);

impl From<String> for WebhookError {
    fn from(s: String) -> Self {
        WebhookError(s)
    }
}

/// Receives task events. Finished events are at-least-once (a failed delivery
/// is retried periodically and on the next startup); progress events are
/// best-effort.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait WebhookSink: Send + Sync {
    async fn deliver(&self, event: &TaskEvent) -> Result<(), WebhookError>;

    /// The receiver this sink delivers to. Instances sharing a database send
    /// each other's pending events only when their sinks' targets are equal.
    fn target(&self) -> String;
}
