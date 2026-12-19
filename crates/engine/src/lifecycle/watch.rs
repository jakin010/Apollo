//! Watching a task, and waiting for it to finish.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::task::Task;

use super::{Engine, Phase};
use crate::error::EngineError;
use crate::watch::progress_watch::ProgressWatch;

impl Engine {
    /// Follows task `id`'s progress (see [`ProgressWatch`]). Subscribed
    /// before its first read, so no change between the two is missed. Its
    /// reads wait out a stalled database, so the webhook progress push and
    /// [`Engine::wait_for`] carry on once it answers again.
    pub fn watch(&self, id: &str) -> ProgressWatch {
        ProgressWatch::new(
            Arc::clone(&self.inner.store),
            id,
            self.inner.bumps.subscribe(),
            // This node runs its tasks as it claims them: none waits here.
            Arc::new(|_: &Task| 0),
        )
    }

    /// [`Engine::watch`] for a client's stream: each read fails with a
    /// storage timeout past `[database].timeout` (`0`: no limit), so a
    /// stalled database ends the stream as unavailable.
    pub fn client_watch(&self, id: &str) -> ProgressWatch {
        let read_limit = match self.config().database.timeout {
            0 => None,
            secs => Some(Duration::from_secs(secs.into())),
        };
        self.watch(id).with_read_limit(read_limit)
    }

    /// The task `id` once it has finished, or as it is when `timeout` runs
    /// out or the lifecycle stops. `None` if there is no such task.
    pub async fn wait_for(&self, id: &str, timeout: Duration) -> Result<Option<Task>, EngineError> {
        let mut watch = self.watch(id);
        let deadline = tokio::time::Instant::now() + timeout;
        let stopping = self.inner.lifecycle.reached(Phase::Stopping);
        tokio::pin!(stopping);
        loop {
            tokio::select! {
                next = tokio::time::timeout_at(deadline, watch.next()) => match next {
                    Ok(Ok(Some(progress))) if !progress.state.is_terminal() => {}
                    Ok(Ok(_)) | Err(_) => break,
                    Ok(Err(e)) => return Err(e),
                },
                () = &mut stopping => break,
            }
        }
        let store = &self.inner.store;
        self.within(async { Ok(store.get_task(id).await?) }).await
    }
}
