//! Finishing an item, and rolling its task's state up.

use std::time::Duration;

use apollo_domain::{Input, Item, ItemState, ModelState, TaskError};
use apollo_storage::Delivery;

use crate::Engine;
use crate::ext::ItemExt;

impl Engine {
    /// Persist an item's final `state`. `None` when it had already finished
    /// (another runner finished it): its runner reports it, this one doesn't.
    /// Otherwise whether its finished webhook is this process's to deliver
    /// (with webhooks off it was stored as delivered).
    async fn finish_item(
        &self, task_id: &str, idx: usize, state: ItemState, error: Option<&TaskError>,
    ) -> Option<bool> {
        // A run that lost its claim writes nothing more.
        if self.lost() {
            return None;
        }
        // The current webhook's, also for a task pinned to an older config.
        let live = self.current().live();
        let delivery = self.delivery(&live);
        match self
            .inner
            .storage
            .set_item_state(task_id, idx, state, error, self.fence(), delivery)
            .await
        {
            Ok(written) => {
                if !written {
                    tracing::info!(
                        task = %task_id, item = idx, state = state.as_str(),
                        "item already finished; not finishing it again"
                    );
                }
                written.then_some(delivery != Delivery::Off)
            }
            // Nothing was stored (each write is one atomic statement), so
            // nothing is reported; the run's final rollup, or the next run,
            // picks it up.
            Err(e) => {
                tracing::error!(
                    task = %task_id, item = idx, state = state.as_str(), error = %e,
                    "could not store the item's final state"
                );
                None
            }
        }
    }

    /// Finalize an item as completed: persist the state, roll up the task, and
    /// fire the terminal webhook.
    pub(super) async fn complete_item(&self, task_id: &str, idx: usize) {
        let Some(claimed) = self
            .finish_item(task_id, idx, ItemState::Completed, None)
            .await
        else {
            return;
        };
        let delivering = claimed.then(|| self.start_delivery(task_id, idx)).flatten();
        self.inner.metrics.item_finished(ItemState::Completed);
        self.rollup_task_state(task_id).await;
        if let Some(delivering) = delivering {
            self.send_webhook(delivering).await;
        }
    }

    /// Mark an item cancelled (preserving any results already produced), roll the
    /// task state up, and fire the terminal webhook.
    pub(crate) async fn cancel_item(&self, task_id: &str, idx: usize) {
        let cancelled = TaskError::cancelled("cancelled");
        let Some(claimed) = self
            .finish_item(task_id, idx, ItemState::Cancelled, Some(&cancelled))
            .await
        else {
            return;
        };
        let delivering = claimed.then(|| self.start_delivery(task_id, idx)).flatten();
        self.inner.metrics.item_finished(ItemState::Cancelled);
        self.rollup_task_state(task_id).await;
        if let Some(delivering) = delivering {
            self.send_webhook(delivering).await;
        }
    }

    /// Mark the item (and its not-yet-done models) failed, in one write, then
    /// fire the webhook. Preserves results from models that already finished on
    /// a prior run, and the errors of models that already failed. If the item
    /// finished meanwhile (elsewhere), nothing is written or reported.
    pub(crate) async fn fail_item(&self, task_id: &str, idx: usize, item: &Item, err: TaskError) {
        if self.lost() {
            return;
        }
        let models: Vec<String> = item
            .models
            .iter()
            .filter(|label| {
                let failed = item
                    .results
                    .get(*label)
                    .is_some_and(|r| r.state == ModelState::Failed);
                !item.model_done(label) && !failed
            })
            .cloned()
            .collect();
        let live = self.current().live();
        let delivery = self.delivery(&live);
        match self
            .inner
            .storage
            .set_item_failed(task_id, idx, &err, &models, self.fence(), delivery)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                tracing::info!(task = %task_id, item = idx, "item already finished; not failing it");
                return;
            }
            // Nothing was stored, so nothing is reported (see finish_item).
            Err(e) => {
                tracing::error!(task = %task_id, item = idx, error = %e, "could not store the item's failure");
                return;
            }
        }
        // With webhooks off it was stored as delivered.
        let delivering = (delivery != Delivery::Off)
            .then(|| self.start_delivery(task_id, idx))
            .flatten();
        self.inner.metrics.item_finished(ItemState::Failed);
        self.rollup_task_state(task_id).await;
        if let Some(delivering) = delivering {
            self.send_webhook(delivering).await;
        }
    }

    /// Recompute the task's lifecycle state from its items and persist it when it
    /// changed. Called as each item reaches a terminal state, so the task flips to
    /// `Completed` exactly when its last item does (and the webhook payload then
    /// carries the correct task state). A task already in a terminal state
    /// (cancelled, failed) keeps it.
    ///
    /// A storage error would leave the task unfinished although its items are,
    /// so this tries again a little later. If it still can't, the finished
    /// webhook's delivery rolls the task up (see `push_webhook`), and failing
    /// that the next start does.
    pub async fn rollup_task_state(&self, task_id: &str) {
        for pause in [0, 500, 2000] {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            // Checked each time: the lease may be lost meanwhile.
            if self.lost() || self.try_rollup_task_state(task_id).await {
                return;
            }
        }
        tracing::error!(task = %task_id, "could not roll up the task's state; left for later");
    }

    /// One go at [`Engine::rollup_task_state`]: `false` on a storage error.
    async fn try_rollup_task_state(&self, task_id: &str) -> bool {
        let task = match self.inner.storage.get_task(task_id).await {
            Ok(Some(t)) => t,
            Ok(None) => return true,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "rollup: could not load the task");
                return false;
            }
        };
        let state = if task.state.is_terminal() {
            task.state
        } else {
            let desired = task.state_from_items();
            if desired != task.state
                && let Err(e) = self
                    .inner
                    .storage
                    .set_task_state(task_id, desired, self.fence())
                    .await
            {
                tracing::warn!(task = %task_id, error = %e, "failed to roll up task state");
                return false;
            }
            desired
        };
        // Once the task is finished for good and no item can still be reading
        // them, remove any staged upload files. They persist across restarts (so
        // resume can re-read them) and are cleaned exactly here — including for
        // cancelled and failed tasks.
        if state.is_terminal() && task.items.iter().all(|it| it.state.is_terminal()) {
            self.cleanup_uploads(&task.items);
        }
        true
    }

    /// Best-effort removal of `Input::Bytes` upload files for a finished task.
    fn cleanup_uploads(&self, items: &[Item]) {
        self.remove_uploads(items.iter().filter_map(|item| match &item.input {
            Input::Bytes { path, .. } => Some(path.as_path()),
            _ => None,
        }));
    }
}
