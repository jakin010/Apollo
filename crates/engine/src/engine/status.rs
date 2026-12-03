//! A point-in-time view of the engine, for `apollo status`.

use std::time::Duration;

use apollo_domain::TaskState;

use crate::dto::{EngineStatus, ModelStatus, StoredCounts, TaskCounts};
use crate::{Engine, EngineError, memory};

/// The longest status and metrics wait for the database: `[database].timeout`
/// up to this, and this when it is 0 (no limit).
const DATABASE_LIMIT: Duration = Duration::from_secs(5);

impl Engine {
    /// Collect the engine's current state. The database counts, and the
    /// blocklists' versions beside them, wait at most `[database].timeout`,
    /// and never more than 5 s.
    pub async fn status(&self) -> EngineStatus {
        self.status_within(self.status_limit()).await
    }

    /// How long [`Engine::status`] waits for the database.
    pub(crate) fn status_limit(&self) -> Duration {
        match self.config().database.timeout {
            0 => DATABASE_LIMIT,
            secs => DATABASE_LIMIT.min(Duration::from_secs(secs.into())),
        }
    }

    /// [`Engine::status`], waiting at most `limit` for the database.
    pub(crate) async fn status_within(&self, limit: Duration) -> EngineStatus {
        let inner = &self.inner;
        let live = self.live();
        let (slots_total, slots_busy, slots_waiting) = inner.gate.snapshot();

        let counts = async {
            let mut tasks = TaskCounts::default();
            for (state, n) in inner.storage.count_tasks_by_state().await? {
                match state {
                    TaskState::Queued => tasks.queued = n,
                    TaskState::Processing => tasks.processing = n,
                    TaskState::Completed => tasks.completed = n,
                    TaskState::Failed => tasks.failed = n,
                    TaskState::Cancelled => tasks.cancelled = n,
                    TaskState::Deleted => tasks.deleted = n,
                }
            }
            let webhooks_pending = match live.webhook {
                Some(_) => Some(inner.storage.items_pending_webhook().await?.len()),
                None => None,
            };
            Ok::<_, EngineError>(StoredCounts {
                tasks,
                webhooks_pending,
            })
        };
        // Best effort, and read alongside the counts under a limit of its
        // own: a list it can't read, or can't read in time, doesn't cost
        // the counts.
        let lists = crate::blocklist::stored_versions(inner.storage.as_ref(), &live.config);
        let (counts, lists) = tokio::join!(
            tokio::time::timeout(limit, counts),
            tokio::time::timeout(limit, lists)
        );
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
        let stored_lists = lists.unwrap_or_else(|_| {
            tracing::debug!(after = ?limit, "status: the blocklist versions timed out");
            Default::default()
        });

        let admitted = inner
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let models = live
            .config
            .models
            .iter()
            .map(|(label, cfg)| {
                let worker = live.registry.get(label).map(|h| h.snapshot());
                ModelStatus {
                    label: label.clone(),
                    repo: cfg.repo.clone(),
                    architecture: cfg.architecture.as_str().to_string(),
                    enabled: cfg.enabled,
                    loaded: worker.as_ref().is_some_and(|w| w.loaded),
                    keep_in_memory: cfg.keep_in_memory,
                    batch: cfg.max_concurrent.max(1) as usize,
                    input_size: worker.as_ref().and_then(|w| w.input_size),
                    queued_jobs: worker.as_ref().map_or(0, |w| w.queued_jobs),
                    admitted: admitted.get(label).copied().unwrap_or(0),
                    loads: worker.as_ref().map_or(0, |w| w.loads),
                    classified: worker.as_ref().map_or(0, |w| w.classified),
                    last_used: worker.as_ref().and_then(|w| w.last_used),
                }
            })
            .collect();

        EngineStatus {
            device: inner.device.to_string(),
            items_in_flight: inner.in_flight.load(std::sync::atomic::Ordering::SeqCst),
            max_pending: live.max_pending,
            slots_total,
            slots_busy,
            slots_waiting,
            memory_bytes: memory::current_memory_bytes(),
            max_memory_bytes: live.max_memory_bytes,
            models,
            blocklists: self.blocklist_status(&stored_lists),
            stored,
        }
    }
}
