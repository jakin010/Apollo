//! The engine's state, for `apollo status`.

use std::collections::BTreeMap;

use apollo_config::Config;

use super::Engine;
use crate::dto::engine_status::EngineStatus;
use crate::ext::ConfigExt;
use crate::status::StatusReader;

impl Engine {
    /// The engine's state now, without reading the database: each model's
    /// resolved device, the memory budgets, the disabled plans, the settings
    /// waiting for a restart, and each list's copy and failed syncs (its
    /// version in the database is left out; see
    /// [`Engine::status_with_stored`]).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "`apollo status` reads it once the app runs on the handle"
        )
    )]
    pub(crate) fn status(&self) -> EngineStatus {
        let inner = &self.inner;
        let counters = inner.metrics.counters();
        StatusReader::new(&self.live(), &inner.admission, &inner.blocklists, counters).read()
    }

    /// [`Engine::status`] with each list's version in the database, read
    /// within `[database].timeout` and never more than 5 s. A list whose
    /// version can't be read, or not in time, shows none.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "`apollo status` reads it once the app runs on the handle"
        )
    )]
    pub(crate) async fn status_with_stored(&self) -> EngineStatus {
        let live = self.live();
        let limit = self.database_limit();
        let stored = tokio::time::timeout(limit, self.stored_blocklist_versions(&live.config))
            .await
            .unwrap_or_else(|_| {
                tracing::debug!(after = ?limit, "status: the blocklist versions timed out");
                Default::default()
            });
        let inner = &self.inner;
        let counters = inner.metrics.counters();
        StatusReader::new(&live, &inner.admission, &inner.blocklists, counters)
            .with_stored_versions(stored)
            .read()
    }

    /// The configured lists' versions in the database, by name. Best
    /// effort: a list whose header can't be read is left out (and logged),
    /// so it doesn't cost the status the rest.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "`apollo status` reads it once the app runs on the handle"
        )
    )]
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
