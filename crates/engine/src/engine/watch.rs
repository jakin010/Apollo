//! Watching a task, and waiting for it to finish.

use std::time::Duration;

use apollo_domain::Task;

use crate::error::EngineError;
use crate::{Engine, TaskWatch};

impl Engine {
    /// Watch the task `id` (see [`TaskWatch`]). Subscribes before the first
    /// read, so no change between the two is missed.
    pub fn watch(&self, id: &str) -> TaskWatch {
        TaskWatch::new(self.clone(), id)
    }

    /// The task `id` once it has finished, or as it is when `timeout` runs out
    /// or the engine's lifecycle is stopping. `None` if there is no such task.
    pub async fn wait_for(&self, id: &str, timeout: Duration) -> Result<Option<Task>, EngineError> {
        let mut watch = self.watch(id);
        let mut latest = None;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, watch.next()).await {
                Ok(Ok(Some(task))) => latest = Some(task),
                Ok(Ok(None)) | Ok(Err(EngineError::ShuttingDown)) => break,
                Ok(Err(e)) => return Err(e),
                Err(_) => break,
            }
        }
        match latest {
            Some(task) => Ok(Some(task)),
            // Timed out before even the first read finished.
            None => self.get_task(id).await,
        }
    }
}
