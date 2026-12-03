//! Sending a task's current state to the receiver.

use apollo_domain::{Task, TaskState};

use crate::Engine;
use crate::dto::{EventKind, TaskEvent};

/// What became of one [`Engine::push_webhook`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pushed {
    /// The receiver took it, or none was needed (a progress event for a task
    /// that has finished meanwhile).
    Done,
    /// Not sent: the task couldn't be read or rolled up, or delivery failed.
    Failed,
    /// Webhooks are off.
    Off,
}

impl Engine {
    /// Load a task for delivery, logging and returning `None` on miss/error.
    async fn load_task_for_webhook(&self, task_id: &str) -> Option<Task> {
        match self.inner.storage.get_task(task_id).await {
            Ok(Some(t)) => Some(t),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(task = %task_id, error = %e, "webhook: could not load task");
                None
            }
        }
    }

    /// Send the task's current state as a `kind` event. Nothing is sent for a
    /// deleted task. A progress event for a task that has finished meanwhile
    /// is dropped (its finished event follows), and a finished event for a
    /// task with items still running goes out as progress. A finished event
    /// for a task whose items have all finished but that isn't rolled up yet
    /// rolls it up first. No bookkeeping.
    pub(super) async fn push_webhook(
        &self, task_id: &str, item_index: usize, kind: EventKind, attempt: u32,
    ) -> Pushed {
        let Some(sink) = self.live().webhook.clone() else {
            return Pushed::Off;
        };
        let Some(mut task) = self.load_task_for_webhook(task_id).await else {
            return Pushed::Failed;
        };
        // A deleted task gets no event: its data is gone, and the client
        // asked for it to be.
        if task.state == TaskState::Deleted {
            return Pushed::Done;
        }
        if kind == EventKind::Finished
            && !task.state.is_terminal()
            && task.state_from_items().is_terminal()
        {
            // The task's rollup didn't land (a storage error as its last item
            // finished): do it now, so the finished event goes out rather than
            // a progress one taken for it. Failing that, it stays pending.
            self.rollup_task_state(task_id).await;
            match self.load_task_for_webhook(task_id).await {
                // Deleted meanwhile.
                Some(t) if t.state == TaskState::Deleted => return Pushed::Done,
                Some(t) if t.state.is_terminal() => task = t,
                _ => return Pushed::Failed,
            }
        }
        let finished = task.state.is_terminal();
        let kind = match kind {
            EventKind::Progress if finished => return Pushed::Done,
            EventKind::Finished if !finished => EventKind::Progress,
            kind => kind,
        };
        let event = TaskEvent {
            kind,
            task,
            attempt,
        };
        let name = match kind {
            EventKind::Progress => "progress",
            EventKind::Finished => "finished",
        };
        let delivered = sink.deliver(&event).await;
        self.inner.metrics.webhook(name, delivered.is_ok());
        match delivered {
            Ok(()) => Pushed::Done,
            Err(e) => {
                tracing::warn!(task = %task_id, item = item_index, error = %e, "webhook delivery failed");
                Pushed::Failed
            }
        }
    }

    /// Fire-and-forget progress event: an item changed state (e.g. it started
    /// processing). Spawned so a slow or unreachable receiver never blocks the
    /// scheduler; not tracked for redelivery (only terminal states are).
    pub(crate) async fn notify_item_change(&self, task_id: &str, item_index: usize) {
        if self.live().webhook.is_none() || self.lost() {
            return;
        }
        // The current webhook, also for a task pinned to an older config.
        let engine = self.current();
        let task_id = task_id.to_string();
        tokio::spawn(async move {
            engine
                .push_webhook(&task_id, item_index, EventKind::Progress, 1)
                .await;
        });
    }
}
