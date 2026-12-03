use std::time::Duration;

use tokio::time::Instant;
use tonic::Status;

/// How long an upload has gone without content.
pub(super) struct Idle {
    limit: Option<Duration>,
    since: Instant,
}

impl Idle {
    /// Idle from now on; without a `limit`, for as long as it takes.
    pub(super) fn new(limit: Option<Duration>) -> Self {
        Self {
            limit,
            since: Instant::now(),
        }
    }

    /// Content arrived and is dealt with: start counting again.
    pub(super) fn reset(&mut self) {
        self.since = Instant::now();
    }

    /// Wait for the client's `next` message, up to the limit.
    pub(super) async fn wait<T>(
        &self, next: impl Future<Output = Result<T, Status>>,
    ) -> Result<T, Status> {
        let Some(limit) = self.limit else {
            return next.await;
        };
        tokio::time::timeout_at(self.since + limit, next)
            .await
            .unwrap_or_else(|_| {
                Err(Status::deadline_exceeded(format!(
                    "no upload content for {}s ([limits].upload_idle_timeout)",
                    limit.as_secs()
                )))
            })
    }
}
