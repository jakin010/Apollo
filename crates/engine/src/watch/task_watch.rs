use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;

use apollo_domain::Task;

use crate::error::EngineError;
use crate::{Engine, Phase};

/// How long a watch waits for an announcement before reading the task again.
const REREAD: Duration = Duration::from_secs(2);

/// The same where no other instance shares the database: for a write that
/// landed but reported an error, which nobody announced.
const REREAD_ALONE: Duration = Duration::from_secs(5);

/// Follows one task: [`TaskWatch::next`] yields the task now, then again each
/// time it changes, and `None` once it has yielded the task finished (or the
/// task is gone). Once the engine's lifecycle is stopping, it fails with
/// [`EngineError::ShuttingDown`].
pub struct TaskWatch {
    engine: Engine,
    id: String,
    changes: broadcast::Receiver<Arc<str>>,
    /// How long to wait for an announcement before reading the task again.
    reread: Duration,
    last: Option<Task>,
    done: bool,
    closed: bool,
}

impl TaskWatch {
    pub(crate) fn new(engine: Engine, id: &str) -> Self {
        Self {
            changes: engine.inner.changes.subscribe(),
            reread: if engine.inner.storage.shared() {
                REREAD
            } else {
                REREAD_ALONE
            },
            engine,
            id: id.to_string(),
            last: None,
            done: false,
            closed: false,
        }
    }

    /// The task's next state; `Ok(None)` when the watch is over.
    pub async fn next(&mut self) -> Result<Option<Task>, EngineError> {
        if self.done {
            return Ok(None);
        }
        let lifecycle = self.engine.inner.lifecycle.clone();
        tokio::select! {
            biased;
            () = lifecycle.reached(Phase::Stopping) => Err(EngineError::ShuttingDown),
            next = self.follow() => next,
        }
    }

    async fn follow(&mut self) -> Result<Option<Task>, EngineError> {
        loop {
            if self.last.is_some() {
                self.changed().await;
            }
            let Some(task) = self.engine.get_task(&self.id).await? else {
                self.done = true;
                return Ok(None);
            };
            if self.last.as_ref() == Some(&task) {
                if self.closed {
                    self.done = true;
                    return Ok(None);
                }
                continue;
            }
            self.done = task.state.is_terminal();
            self.last = Some(task.clone());
            return Ok(Some(task));
        }
    }

    /// Wait until the task may have changed: its id is announced,
    /// announcements were missed, or `reread` has passed (another instance
    /// sharing the database changes tasks without announcing it here).
    async fn changed(&mut self) {
        let deadline = tokio::time::Instant::now() + self.reread;
        loop {
            match tokio::time::timeout_at(deadline, self.changes.recv()).await {
                Err(_) => return,
                Ok(Ok(id)) if *id == *self.id => return,
                Ok(Ok(_)) => {}
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => return,
                // No more announcements (cannot happen while the engine
                // lives, since the watch holds it): reload once more, then end.
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    self.closed = true;
                    return;
                }
            }
        }
    }
}
