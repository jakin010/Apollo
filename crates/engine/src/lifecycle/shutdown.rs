//! Startup recovery, draining, and handing this process's tasks back as it
//! stops.

use std::time::Duration;

use super::{Engine, HAND_BACK_LIMIT};
use crate::error::EngineError;

impl Engine {
    /// Startup recovery, run once before serving: writes this main's row in
    /// `nodes`, sends the FINISHED events a crash stranded, and on SQLite puts
    /// the tasks an earlier process held back into the line, which counts a crash
    /// of each that had stored nothing. Then it takes work from the line for each
    /// free slot and cleans up, until the engine drains or stops. Returns how
    /// many tasks it put back. A caller that stops waiting cuts nothing short.
    pub async fn recover(&self) -> Result<usize, EngineError> {
        self.inner.scheduler.recover().await
    }

    /// A drain, as `apollo drain` or a stop's first step: the lifecycle
    /// drains, nothing more is taken from the line, then the runs are waited
    /// for, `wait` at most (`None`: as long as they take). A forced stop cuts it
    /// short. Returns whether every run ended.
    pub async fn drain(&self, wait: Option<Duration>) -> bool {
        self.inner.lifecycle.drain();
        self.inner.scheduler.drain(wait).await
    }

    /// Graceful-shutdown hook, called once the server has stopped accepting
    /// requests: stops this process's runs and hands their tasks back, so a
    /// clean restart doesn't count a crash and another instance may take them at
    /// once, then stops the background loops. It waits as long
    /// as the database takes; [`Engine::hand_back`] gives up after
    /// [`HAND_BACK_LIMIT`]. The label downloads stop first.
    pub async fn shutdown(&self) {
        self.inner.label_fetch.stop();
        self.inner.scheduler.hand_back_within(Duration::MAX).await;
        self.stop_background();
    }

    /// [`Engine::shutdown`], giving up after [`HAND_BACK_LIMIT`] (the
    /// database doesn't answer): the claims not handed back then run out after
    /// the lease, and each counts a crash of a task that had stored nothing.
    /// Returns whether it finished.
    pub async fn hand_back(&self) -> bool {
        self.inner.label_fetch.stop();
        let finished = self.inner.scheduler.hand_back_within(HAND_BACK_LIMIT).await;
        self.stop_background();
        finished
    }
}
