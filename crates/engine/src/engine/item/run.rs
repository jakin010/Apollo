//! Running one item from start to end, and its retries.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use apollo_domain::{Item, ItemState, TaskError};
use apollo_storage::Delivery;

use super::fetch::blake3_hex;
use super::fetched_input::FetchedInput;
use super::model_run::ModelRun;
use super::set_outcome::SetOutcome;
use crate::Engine;
use crate::ext::{InputExt, ItemExt};
use crate::priority_gate::GatePermit;

impl Engine {
    /// Process one item: skip if already terminal, fetch the input once, run every
    /// requested model (resumed models skipped), then mark the item terminal and
    /// fire its webhook. Owns `self` so it can be spawned per item.
    pub(crate) async fn run_item(
        self, task_id: String, idx: usize, mut item: Item, cancel: Arc<AtomicBool>,
        reservation: crate::Reservation,
    ) {
        // Release the admission reservation on every exit path.
        let _reservation = reservation;

        // recover() already re-fired webhooks for terminal items.
        if item.state.is_terminal() {
            return;
        }
        // Cancelled before this item started: mark it and stop.
        if cancel.load(Ordering::SeqCst) {
            self.cancel_item(&task_id, idx).await;
            return;
        }
        // Resumed item whose models all finished but never got marked complete
        // (crash between the last result and the item transition): finalize without
        // re-fetching or re-running anything.
        if !item.models.is_empty() && item.models.iter().all(|m| item.model_done(m)) {
            self.complete_item(&task_id, idx).await;
            return;
        }

        // Content cache — URL fast path: when every still-pending model resolves
        // through the url->content-hash->result chain, persist those results and
        // finish without fetching or running anything (bounded by the cache TTL).
        // Skipped for pipeline items: the URL fast path resolves every model from
        // cache at once, which would bypass the per-step gate (a step the gate
        // should skip could be resurrected from another task's content cache).
        // Pipelines consult the content cache per step, after the gate decision.
        if self.cache_enabled()
            && item.pipeline.is_none()
            && let Some(url) = item.input.url()
            && self.try_url_cache(&task_id, idx, &item, url).await
        {
            self.complete_item(&task_id, idx).await;
            return;
        }

        // Bound concurrent items globally (a coarse VRAM/throughput cap; the real
        // GPU batching happens inside each model worker). Admission is by priority:
        // an item's priority is the highest among the models it targets, so a
        // high-priority item is admitted ahead of earlier-queued lower-priority ones.
        // The slot is held while fetching and running models, and released while
        // backing off between retries.
        let priority = self.item_priority(&item);
        // Waiting for a slot can take a while: a cancel meanwhile ends the wait,
        // so the item stops counting toward the admission limits at once.
        let Some(granted) = self.slot_or_cancel(priority, &cancel).await else {
            self.cancel_item(&task_id, idx).await;
            return;
        };
        let mut permit = Some(granted);

        match self
            .inner
            .storage
            // Not a finish: no delivery to record.
            .set_item_state(
                &task_id,
                idx,
                ItemState::Processing,
                None,
                self.fence(),
                Delivery::Off,
            )
            .await
        {
            Ok(true) => {}
            // It finished meanwhile: another runner (an instance that took
            // the task over) ran it.
            Ok(false) => {
                tracing::info!(task = %task_id, item = idx, "item already finished; not running it");
                return;
            }
            Err(e) => {
                tracing::error!(task = %task_id, item = idx, error = %e, "set item processing");
            }
        }
        self.notify_item_change(&task_id, idx).await;

        tracing::debug!(task = %task_id, item = idx, models = item.models.len(), "processing item");
        // Fetch with retries: a transient failure (e.g. an unreachable host) puts
        // the item into `Retrying` and tries again, up to `[app].max_retries`. A
        // permanent one (refused URL, undecodable content) fails at once.
        let max_retries = self.config().app.max_retries;
        let FetchedInput {
            fetched,
            content_hash,
            used_fallback,
        } = loop {
            let fetched = self
                .fetch_item(&item.input, item.content_hash.as_deref(), &cancel)
                .await;
            if cancel.load(Ordering::SeqCst) {
                self.cancel_item(&task_id, idx).await;
                return;
            }
            if let Err(e) = &fetched {
                self.inner.metrics.fetch_failed(e.is_transient());
            }
            match fetched {
                Ok(f) => break f,
                Err(e) if e.is_transient() && item.retries < max_retries => {
                    let err = e.to_fetch_error();
                    if !self
                        .retry_after_failure(
                            &task_id, idx, &mut item, err, &mut permit, priority, &cancel,
                        )
                        .await
                    {
                        return;
                    }
                }
                Err(e) => {
                    // Permanent, or retries exhausted: dead-lettered failure.
                    self.fail_item(&task_id, idx, &item, e.to_fetch_error())
                        .await;
                    return;
                }
            }
        };

        // Reported with the task; its webhooks carry it from the next event on.
        // An upload hashed while it was staged has it stored already.
        if let Some(ch) = &content_hash
            && item.content_hash.as_ref() != Some(ch)
        {
            match self
                .inner
                .storage
                .set_item_content_hash(&task_id, idx, ch, self.fence())
                .await
            {
                Ok(true) => item.content_hash = Some(ch.clone()),
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(task = %task_id, item = idx, error = %e, "store content hash");
                }
            }
        }
        // The cache is keyed by the content hash, only when it is enabled, and
        // only by a hash stored with the item: a delete of the task finds the
        // content's cache entries by it.
        let content_hash = content_hash
            .filter(|ch| self.cache_enabled() && item.content_hash.as_ref() == Some(ch));

        let fresh_after = self.cache_fresh_after();
        // The url->content hint is keyed by `main`, so only record it when the
        // bytes actually came from `main` (not from the fallback).
        let url_hash = if used_fallback || content_hash.is_none() {
            None
        } else {
            // Not for a local file: another host's file at that path, or the
            // same path rewritten, is other bytes.
            item.input
                .url()
                .filter(|u| !apollo_media::LocalMedia::is_local_source(&u.main))
                .map(|u| blake3_hex(u.main.as_bytes()))
        };

        // Pipeline items run as an ordered, gated sequence with strict failure
        // semantics; the input was fetched once above and is reused per step.
        if let Some(name) = item.pipeline.clone() {
            self.run_pipeline(
                &task_id,
                idx,
                item,
                &name,
                &fetched,
                content_hash.as_deref(),
                url_hash.as_deref(),
                fresh_after,
                &cancel,
                &mut permit,
                priority,
            )
            .await;
            return;
        }

        // Parallel set: the models run concurrently (each has its own worker
        // thread, and a video scan's frame extraction overlaps the others'
        // inference); a model failure does not sink its siblings. Models that
        // failed transiently are retried (only those — finished models are kept)
        // up to `[app].max_retries`; after that the item completes with the
        // per-model errors. A result that still can't be stored then fails the
        // item, which stores the error for that model.
        let mut permanent_failures: HashSet<String> = HashSet::new();
        let unstored = loop {
            if cancel.load(Ordering::SeqCst) {
                self.cancel_item(&task_id, idx).await;
                return;
            }
            let todo: Vec<String> = item
                .models
                .iter()
                .filter(|label| !item.model_done(label) && !permanent_failures.contains(*label))
                .cloned()
                .collect();
            let ctx = ModelRun {
                task_id: &task_id,
                idx,
                item: &item,
                fetched: &fetched,
                content_hash: content_hash.as_deref(),
                url_hash: url_hash.as_deref(),
                fresh_after,
                cancel: &cancel,
                text_input: None,
            };
            let outcomes =
                futures::future::join_all(todo.iter().map(|label| self.run_set_model(&ctx, label)))
                    .await;

            let mut retryable: Option<TaskError> = None;
            let mut unstored: Option<TaskError> = None;
            let mut cancelled = false;
            for (label, outcome) in todo.into_iter().zip(outcomes) {
                match outcome {
                    SetOutcome::Finished(result) => {
                        item.results.insert(label, result);
                    }
                    SetOutcome::Failed { result, transient } => {
                        if transient {
                            retryable = result.error.clone();
                        } else {
                            permanent_failures.insert(label.clone());
                        }
                        item.results.insert(label, result);
                    }
                    SetOutcome::Unstored(err) => {
                        // What a previous attempt left in memory isn't stored.
                        item.results.remove(&label);
                        retryable = Some(err.clone());
                        unstored = Some(err);
                    }
                    SetOutcome::Cancelled => cancelled = true,
                }
            }
            if cancelled {
                self.cancel_item(&task_id, idx).await;
                return;
            }

            match retryable {
                Some(err) if item.retries < max_retries => {
                    if !self
                        .retry_after_failure(
                            &task_id, idx, &mut item, err, &mut permit, priority, &cancel,
                        )
                        .await
                    {
                        return;
                    }
                }
                _ => break unstored,
            }
        };

        match unstored {
            Some(err) => self.fail_item(&task_id, idx, &item, err).await,
            None => self.complete_item(&task_id, idx).await,
        }
    }

    /// Record a failed attempt that will be retried: bump and persist the retry
    /// count, mark the item `Retrying` (keeping the error for diagnostics; the
    /// wire still reports the task as processing), notify, and back off. The
    /// concurrency slot is released during the backoff so a retrying item never
    /// blocks other work. Returns `false` if the task was cancelled meanwhile (the
    /// item is then already marked cancelled), or the item finished elsewhere.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn retry_after_failure(
        &self, task_id: &str, idx: usize, item: &mut Item, err: TaskError,
        permit: &mut Option<GatePermit>, priority: i32, cancel: &AtomicBool,
    ) -> bool {
        let max = self.config().app.max_retries;
        item.retries += 1;
        if let Err(e) = self
            .inner
            .storage
            .set_item_retries(task_id, idx, item.retries, self.fence())
            .await
        {
            tracing::warn!(
                task = %task_id, item = idx, retries = item.retries, error = %e,
                "could not store the item's retry count"
            );
        }
        if let Ok(false) = self
            .inner
            .storage
            // Not a finish: no delivery to record.
            .set_item_state(
                task_id,
                idx,
                ItemState::Retrying,
                Some(&err),
                self.fence(),
                Delivery::Off,
            )
            .await
        {
            return false;
        }
        tracing::warn!(
            task = %task_id, item = idx, attempt = item.retries, max,
            error = %err.message, "item attempt failed; will retry"
        );
        self.notify_item_change(task_id, idx).await;

        permit.take();
        // A cancel during the backoff or the wait for a slot ends it at once,
        // so the item stops counting toward the admission limits.
        if self
            .sleep_or_cancel(retry_backoff(item.retries), cancel)
            .await
        {
            self.cancel_item(task_id, idx).await;
            return false;
        }
        match self.slot_or_cancel(priority, cancel).await {
            Some(granted) => *permit = Some(granted),
            None => {
                self.cancel_item(task_id, idx).await;
                return false;
            }
        }
        !matches!(
            self.inner
                .storage
                // Not a finish: no delivery to record.
                .set_item_state(
                    task_id,
                    idx,
                    ItemState::Processing,
                    None,
                    self.fence(),
                    Delivery::Off
                )
                .await,
            Ok(false)
        )
    }

    /// An item's scheduling priority: the maximum `priority` among the models it
    /// targets (default 0 when none are known).
    fn item_priority(&self, item: &Item) -> i32 {
        let config = self.config();
        item.models
            .iter()
            .filter_map(|m| config.models.get(m))
            .map(|m| m.priority)
            .max()
            .unwrap_or(0)
    }
}

/// Backoff before the Nth retry: 1s, 2s, 4s, 8s, … capped at 30s.
fn retry_backoff(attempt: u32) -> Duration {
    let secs = 1u64
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u64::MAX);
    Duration::from_secs(secs.min(30))
}
