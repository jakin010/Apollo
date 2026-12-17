//! Handing this process's tasks back as it stops.

use std::time::Duration;

use crate::{Engine, HAND_BACK_LIMIT};

impl Engine {
    /// Graceful-shutdown hook, called once the server has stopped accepting
    /// requests. Stops this process's runs and hands their tasks back, so a
    /// clean restart (e.g. a deploy) doesn't count toward the poison-task cap
    /// and another instance may take them at once. It waits as long as the
    /// database takes; the server calls [`Engine::hand_back`], which gives up
    /// after [`HAND_BACK_LIMIT`].
    pub async fn shutdown(&self) {
        self.stop_label_fetches();
        self.hand_back_all().await;
    }

    /// [`Engine::shutdown`], giving up after [`HAND_BACK_LIMIT`] (the database
    /// doesn't answer). Returns whether it finished.
    pub async fn hand_back(&self) -> bool {
        self.shutdown_within(HAND_BACK_LIMIT).await
    }

    /// [`Engine::shutdown`], giving up after `limit`. The claims not handed
    /// back then lapse after the lease, and each counts a resume attempt
    /// when it is taken over.
    pub(crate) async fn shutdown_within(&self, limit: Duration) -> bool {
        if tokio::time::timeout(limit, self.shutdown()).await.is_ok() {
            return true;
        }
        tracing::warn!(
            after = ?limit,
            lease = ?self.inner.lease_ttl,
            "could not hand the tasks back in time; their claims lapse after the lease, and each counts a resume attempt when it is taken over"
        );
        false
    }
}
