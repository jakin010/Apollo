//! The engine's state, for `apollo status`.

use std::collections::BTreeMap;

use apollo_config::Config;
use apollo_domain::task::TaskState;

use super::Engine;
use crate::dto::engine_status::EngineStatus;
use crate::dto::{StoredCounts, TaskCounts};
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::status::StatusReader;

impl Engine {
    /// The engine's state now, without reading the database: what runs here,
    /// what waits as it was counted last, each model's
    /// resolved device, the memory budgets, the disabled plans, the settings
    /// waiting for a restart, the judges, and each list's copy and failed syncs (its
    /// version in the database and the stored counts are left out; see
    /// [`Engine::status_with_stored`]).
    pub fn status(&self) -> EngineStatus {
        let inner = &self.inner;
        let counters = inner.metrics.counters();
        StatusReader::new(
            &self.live(),
            inner.scheduler.admission().taken(),
            &inner.blocklists,
            counters,
        )
        .with_line(inner.scheduler.line_counts().numbers())
        .with_secret_watch(self.secret_watch())
        .read()
    }

    /// [`Engine::status`] with what it reads from the database: the tasks by
    /// state, the FINISHED events not delivered yet (with a webhook
    /// configured) and each list's version. Each read waits
    /// `[database].timeout`, never more than 5 s; counts that can't be read
    /// in time are `None`, and a list whose version can't be read shows
    /// none.
    pub async fn status_with_stored(&self) -> EngineStatus {
        let live = self.live();
        let limit = self.database_limit();
        let (versions, counts) = tokio::join!(
            tokio::time::timeout(limit, self.stored_blocklist_versions(&live.config)),
            tokio::time::timeout(limit, self.stored_counts(&live.config)),
        );
        let versions = versions.unwrap_or_else(|_| {
            tracing::debug!(after = ?limit, "status: the blocklist versions timed out");
            Default::default()
        });
        let stored = match counts {
            Ok(Ok(counts)) => Some(counts),
            Ok(Err(e)) => {
                tracing::debug!(error = %e, "status: the database counts failed");
                None
            }
            Err(_) => {
                tracing::debug!(after = ?limit, "status: the database counts timed out");
                None
            }
        };
        let inner = &self.inner;
        let counters = inner.metrics.counters();
        let taken = inner.scheduler.admission().taken();
        let mut status = StatusReader::new(&live, taken, &inner.blocklists, counters)
            .with_line(inner.scheduler.line_counts().numbers())
            .with_stored_versions(versions)
            .with_secret_watch(self.secret_watch())
            .read();
        status.stored = stored;
        status
    }

    /// The tasks in the database by state, and the FINISHED events not
    /// delivered yet when `config` has a webhook on.
    async fn stored_counts(&self, config: &Config) -> Result<StoredCounts, EngineError> {
        let store = &self.inner.store;
        let mut tasks = TaskCounts::default();
        for (state, n) in store.count_tasks_by_state().await? {
            match state {
                TaskState::Queued => tasks.queued = n,
                TaskState::Processing => tasks.processing = n,
                TaskState::Completed => tasks.completed = n,
                TaskState::Failed => tasks.failed = n,
                TaskState::Cancelled => tasks.cancelled = n,
                TaskState::Deleted => tasks.deleted = n,
            }
        }
        let webhooks_pending = match &config.webhook {
            Some(webhook) if webhook.enabled => Some(store.count_pending_events().await?),
            _ => None,
        };
        Ok(StoredCounts {
            tasks,
            webhooks_pending,
        })
    }

    /// The configured lists' versions in the database, by name. Best
    /// effort: a list whose header can't be read is left out (and logged),
    /// so it doesn't cost the status the rest.
    async fn stored_blocklist_versions(&self, config: &Config) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for name in config.configured_lists().into_keys() {
            match self.inner.store.blocklist_header(&name).await {
                Ok(Some(header)) => {
                    out.insert(name, header.version);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!(list = %name, error = %e, "status: reading a blocklist's version");
                }
            }
        }
        out
    }
}
