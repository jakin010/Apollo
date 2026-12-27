use std::sync::Arc;
use std::time::{Duration, SystemTime};

use apollo_config::Config;
use apollo_domain::SystemTimeExt;
use apollo_storage::store::Storage;
use tokio::task::JoinHandle;

use super::UploadSweep;

/// How often the maintenance pass runs.
const EVERY: Duration = Duration::from_secs(3600);

/// The config a pass reads its settings from: the current one, so a reload
/// applies to the next pass.
type CurrentConfig = Arc<dyn Fn() -> Arc<Config> + Send + Sync>;

/// The hourly maintenance of the new path: purges the finished tasks older
/// than `[database].retention` (when set) and the result-cache entries older
/// than `[cache].ttl_secs` (when the cache is on with a TTL), forgets the
/// machines not seen for a day, and sweeps the staged uploads no unfinished task
/// reads. Cheap to clone; clones share
/// everything.
#[derive(Clone)]
pub(crate) struct Maintenance {
    store: Arc<dyn Storage>,
    config: CurrentConfig,
    pub(super) uploads: Arc<UploadSweep>,
}

impl Maintenance {
    /// Maintains `store`, reading its settings from `config()` on every
    /// pass, and sweeping `uploads`.
    pub(crate) fn new(
        store: Arc<dyn Storage>, config: impl Fn() -> Arc<Config> + Send + Sync + 'static,
        uploads: UploadSweep,
    ) -> Self {
        Self {
            store,
            config: Arc::new(config),
            uploads: Arc::new(uploads),
        }
    }

    /// Runs a pass at once, then every hour, until the returned task is
    /// aborted. The first sweeps every orphaned upload ([`UploadSweep::sweep_all`])
    /// unless `own_uploads_only`, the later ones only this node's
    /// ([`UploadSweep::sweep_own`]).
    pub(crate) fn spawn(&self, own_uploads_only: bool) -> JoinHandle<()> {
        let maintenance = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(EVERY);
            let mut sweep_all = !own_uploads_only;
            loop {
                tick.tick().await;
                maintenance
                    .pass(SystemTime::now().unix_secs(), sweep_all)
                    .await;
                sweep_all = false;
            }
        })
    }

    /// One pass at the unix time `now`, sweeping every orphaned upload with
    /// `sweep_all`, else only this node's. A failure is logged, and the next
    /// pass tries again.
    pub(crate) async fn pass(&self, now: i64, sweep_all: bool) {
        let config = (self.config)();
        self.purge_finished(&config, now).await;
        self.purge_cache(&config, now).await;
        self.forget_old_nodes().await;
        let store = self.store.as_ref();
        if sweep_all {
            self.uploads.sweep_all(store).await;
        } else {
            self.uploads.sweep_own(store).await;
        }
    }

    /// Removes the finished tasks last updated longer than
    /// `[database].retention` before `now`.
    async fn purge_finished(&self, config: &Config, now: i64) {
        let Some(spec) = config.database.retention.as_deref() else {
            return;
        };
        let Ok(window) = spec.parse::<apollo_config::Duration>() else {
            tracing::warn!(retention = %spec, "could not parse the retention window; no tasks purged");
            return;
        };
        let cutoff = cutoff_before(now, window.as_secs());
        match self.store.purge_finished_before(cutoff).await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "retention purge"),
            Err(e) => tracing::warn!(error = %e, "retention purge failed"),
        }
    }

    /// Removes the result-cache entries older than `[cache].ttl_secs` before
    /// `now`, when the cache is on with a TTL.
    async fn purge_cache(&self, config: &Config, now: i64) {
        let Some(ttl) = config
            .cache
            .as_ref()
            .filter(|cache| cache.enabled)
            .and_then(|cache| cache.ttl_secs)
        else {
            return;
        };
        match self.store.purge_cache_before(cutoff_before(now, ttl)).await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "cache purge"),
            Err(e) => tracing::warn!(error = %e, "cache purge failed"),
        }
    }

    async fn forget_old_nodes(&self) {
        match self.store.remove_old_nodes().await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "forgot machines not seen for a day"),
            Err(error) => tracing::warn!(%error, "could not forget old machines"),
        }
    }
}

/// The unix time `age_secs` before `now`. An age too long for an `i64`
/// (`u64::MAX` meaning "forever") lands far in the past instead of wrapping
/// into the future.
pub(super) fn cutoff_before(now: i64, age_secs: u64) -> i64 {
    now.saturating_sub(i64::try_from(age_secs).unwrap_or(i64::MAX))
}
