use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_storage::store::Storage;
use tokio::task::JoinHandle;

use super::WebhookSink;
use super::dto::TaskEvent;
use crate::dto::EventKind;
use crate::metrics::Metrics;
use crate::tasks::ResultReader;
use crate::watch::progress_watch::ProgressWatch;

/// Pushes one task's PROGRESS events to the sink as its [`ProgressWatch`]
/// sees it move on, best-effort: an event the receiver refuses is not sent
/// again, and nothing is written to the outbox. The progress the watch
/// starts with is not pushed (nothing moved yet), nor is the end: the
/// FINISHED event goes out from the outbox. Each send counts in `metrics`.
pub(crate) struct ProgressPush {
    store: Arc<dyn Storage>,
    sink: Arc<dyn WebhookSink>,
    task_id: String,
    watch: ProgressWatch,
    metrics: Arc<Metrics>,
}

impl ProgressPush {
    /// The push of task `task_id`, which `watch` follows.
    pub(crate) fn new(
        store: Arc<dyn Storage>, sink: Arc<dyn WebhookSink>, task_id: &str, watch: ProgressWatch,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            store,
            sink,
            task_id: task_id.to_string(),
            watch,
            metrics,
        }
    }

    /// Pushes until the task has finished or is gone, or its watch fails.
    pub(crate) fn spawn(self) -> JoinHandle<()> {
        tokio::spawn(self.run())
    }

    async fn run(mut self) {
        let mut first = true;
        loop {
            let progress = match self.watch.next().await {
                Ok(Some(progress)) => progress,
                Ok(None) => return,
                Err(e) => {
                    tracing::warn!(error = %e, "webhook: could not follow a task's progress");
                    return;
                }
            };
            if progress.state.is_terminal() {
                return;
            }
            if std::mem::take(&mut first) {
                continue;
            }
            self.push().await;
        }
    }

    /// Sends the task as it is stored now, as `Tasks.Get` returns it in the
    /// DEFAULT view, as a PROGRESS event, unless it has finished meanwhile
    /// (its FINISHED event follows from the outbox) or is gone.
    async fn push(&self) {
        let task_id = self.task_id.as_str();
        let store = self.store.as_ref();
        let mut task = match store.get_task(task_id).await {
            Ok(Some(task)) if !task.state.is_terminal() => task,
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "webhook: could not read the task");
                return;
            }
        };
        match ResultReader::new(store).fill(&mut task).await {
            Ok(true) if !task.state.is_terminal() => {}
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "webhook: could not read the task's results");
                return;
            }
        }
        let event = TaskEvent {
            kind: EventKind::Progress,
            task,
            attempt: 1,
            passthrough: BTreeMap::new(),
        };
        let delivered = self.sink.deliver(&event).await;
        self.metrics.webhook("progress", delivered.is_ok());
        if let Err(e) = delivered {
            tracing::warn!(task = %task_id, error = %e, "webhook progress delivery failed");
        }
    }
}
