//! The engine's metrics in the Prometheus text format, and the refusals the
//! listeners count.

use std::time::Duration;

use super::Engine;
use crate::status::StatusReader;

/// The longest the metrics wait for the database: `[database].timeout` up
/// to this, and this when it is 0 (no limit).
const DATABASE_LIMIT: Duration = Duration::from_secs(5);

impl Engine {
    /// Count a connection or request that `listener`'s allow list refused
    /// (`apollo_listener_refused_total`).
    pub fn note_refused(&self, listener: &'static str) {
        self.inner.metrics.note_refused(listener);
    }

    /// The current metrics in the Prometheus text format. The database
    /// counts wait at most `[database].timeout`, and never more than 5 s;
    /// without them, `apollo_tasks` and `apollo_webhooks_pending` are left
    /// out.
    pub async fn metrics_text(&self) -> String {
        self.metrics_within(self.database_limit()).await
    }

    /// How long the metrics and the status wait for the database:
    /// `[database].timeout` up to 5 s, and 5 s when it is 0 (no limit).
    pub(super) fn database_limit(&self) -> Duration {
        match self.config().database.timeout {
            0 => DATABASE_LIMIT,
            secs => DATABASE_LIMIT.min(Duration::from_secs(secs.into())),
        }
    }

    /// [`Engine::metrics_text`], waiting at most `limit` for the database.
    pub async fn metrics_within(&self, limit: Duration) -> String {
        let inner = &self.inner;
        // One snapshot for the status and the text, so they agree.
        let live = self.live();
        let counters = inner.metrics.counters();
        let taken = inner.scheduler.admission().taken();
        let status = StatusReader::new(&live, taken, &inner.blocklists, counters)
            .with_line(inner.scheduler.line_counts().numbers())
            .with_secret_watch(self.secret_watch())
            .read();
        inner
            .metrics
            .text_within(&live, &status, &*inner.store, &inner.blocklists, limit)
            .await
    }
}
