//! Startup recovery, draining, and handing this process's tasks back as it
//! stops.

use std::time::Duration;

use super::{Engine, HAND_BACK_LIMIT};
use crate::error::EngineError;

impl Engine {
    /// Startup recovery, run once before serving: sends the FINISHED events
    /// a crash stranded, resumes the unfinished tasks this node may take (on
    /// SQLite every one), then starts the takeover loop, which keeps looking
    /// for tasks nobody holds and, on a shared database, for those whose
    /// lease lapsed. A takeover of a claim that was never handed back counts
    /// a resume attempt. Returns how many tasks it resumed. A caller that
    /// stops waiting cuts no claim short.
    pub async fn recover(&self) -> Result<usize, EngineError> {
        self.inner.scheduler.recover().await
    }

    /// A drain, as `apollo drain` or a stop's first step: the lifecycle
    /// drains, no new claims are taken, the unstarted runs others may take
    /// are handed back, then the other runs are waited for, `wait` at most
    /// (`None`: as long as they take). A forced stop cuts it short. Returns
    /// whether every run ended.
    pub async fn drain(&self, wait: Option<Duration>) -> bool {
        self.inner.lifecycle.drain();
        self.inner.scheduler.drain(wait).await
    }

    /// Graceful-shutdown hook, called once the server has stopped accepting
    /// requests: stops this process's runs and hands their tasks back, so a
    /// clean restart doesn't count a resume attempt and another instance may
    /// take them at once, then stops the background loops. It waits as long
    /// as the database takes; [`Engine::hand_back`] gives up after
    /// [`HAND_BACK_LIMIT`]. The label downloads stop first.
    pub async fn shutdown(&self) {
        self.inner.label_fetch.stop();
        self.inner.scheduler.hand_back_within(Duration::MAX).await;
        self.stop_background();
    }

    /// [`Engine::shutdown`], giving up after [`HAND_BACK_LIMIT`] (the
    /// database doesn't answer): the claims not handed back then lapse after
    /// the lease, and each counts a resume attempt when it is taken over.
    /// Returns whether it finished.
    pub async fn hand_back(&self) -> bool {
        self.inner.label_fetch.stop();
        let finished = self.inner.scheduler.hand_back_within(HAND_BACK_LIMIT).await;
        self.stop_background();
        finished
    }
}
