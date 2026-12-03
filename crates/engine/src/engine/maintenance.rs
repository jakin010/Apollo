//! The hourly maintenance timer.

use std::time::{Duration, SystemTime};

use apollo_domain::SystemTimeExt;

use crate::Engine;

impl Engine {
    /// Start the hourly maintenance loop: purge finished tasks older than
    /// `database.retention` (when set) and result-cache entries older than
    /// `cache.ttl_secs` (when the cache is enabled with a TTL), and sweep this
    /// process's orphaned uploads. The settings are read from the current config on every
    /// pass, so a reload applies to the next one.
    pub(crate) fn spawn_maintenance(&self) {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(3600));
            let mut first = true;
            loop {
                tick.tick().await;
                let config = engine.config();
                let retention = config.database.retention.as_deref().and_then(|spec| {
                    let window = spec.parse::<apollo_config::Duration>();
                    if window.is_err() {
                        tracing::warn!(retention = %spec, "could not parse retention window; skipped");
                    }
                    window.ok().map(apollo_config::Duration::as_secs)
                });
                let cache_ttl = config
                    .cache
                    .as_ref()
                    .filter(|c| c.enabled)
                    .and_then(|c| c.ttl_secs);
                let now = SystemTime::now().unix_secs();
                if let Some(secs) = retention {
                    let cutoff = cutoff_before(now, secs);
                    match engine.inner.storage.purge_finished_before(cutoff).await {
                        Ok(n) if n > 0 => tracing::info!(removed = n, "retention purge"),
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "retention purge failed"),
                    }
                }
                if let Some(ttl) = cache_ttl {
                    match engine
                        .inner
                        .storage
                        .purge_cache_before(cutoff_before(now, ttl))
                        .await
                    {
                        Ok(n) if n > 0 => tracing::info!(removed = n, "cache purge"),
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "cache purge failed"),
                    }
                }
                // The first pass is right at startup, where `recover` sweeps.
                if first {
                    first = false;
                    continue;
                }
                engine.sweep_own_uploads().await;
            }
        });
    }
}

/// The unix time `age_secs` before `now`. An age too long for an `i64`
/// (`u64::MAX` meaning "forever") lands far in the past instead of wrapping
/// into the future.
pub(super) fn cutoff_before(now: i64, age_secs: u64) -> i64 {
    now.saturating_sub(i64::try_from(age_secs).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::cutoff_before;

    #[test]
    fn a_cutoff_lies_the_age_before_now() {
        assert_eq!(cutoff_before(1_000_000, 0), 1_000_000);
        assert_eq!(cutoff_before(1_000_000, 3_600), 996_400);
    }

    #[test]
    fn an_age_of_u64_max_puts_the_cutoff_in_the_past_not_the_future() {
        let now = 1_800_000_000;
        assert_eq!(cutoff_before(now, u64::MAX), now - i64::MAX);
        assert!(cutoff_before(now, u64::MAX) < now);
    }

    #[test]
    fn an_age_just_past_i64_max_is_clamped_like_i64_max() {
        let now = 1_800_000_000;
        let first_too_long = i64::MAX.unsigned_abs() + 1;
        assert_eq!(
            cutoff_before(now, first_too_long),
            cutoff_before(now, i64::MAX.unsigned_abs())
        );
    }

    #[test]
    fn a_cutoff_before_a_negative_now_saturates_instead_of_overflowing() {
        assert_eq!(cutoff_before(-10, u64::MAX), i64::MIN);
    }
}
