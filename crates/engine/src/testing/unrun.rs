use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use apollo_domain::task::Task;
use apollo_storage::dto::Freed;
use apollo_storage::store::Storage;

use crate::admission::LineCounts;
use crate::live::Live;
use crate::scheduler::Start;
use crate::submit::{Claim, RunsSubmitted, Submit};
use crate::testing::live::TinyLive;
use crate::uploads::Uploads;

/// Runs no task, for tests that look at the submission alone.
pub(crate) enum Unrun {
    /// Each is stored with a claim, as with a free slot.
    AtOnce,
    /// Each goes into the line, as without one.
    Waiting,
}

impl RunsSubmitted for Unrun {
    fn start_now(&self, _task: &Task, _models: &[String]) -> Option<Start> {
        match self {
            Self::AtOnce => Some(Start::unlimited()),
            Self::Waiting => None,
        }
    }

    fn run_submitted(&self, _task: &Task, _claim: Claim, _start: Start) {}

    fn give_up(&self, _task_id: &str, _token: String, _freed: Freed) {}

    fn task_waits(&self) {}
}

impl Unrun {
    /// A `Submit` over `store` for tests that store no task.
    pub(crate) fn submit_to(store: Arc<dyn Storage>) -> Submit {
        let (live, _folders) = TinyLive::new("").into_shared();
        Self::AtOnce.submit_under(store, live, Uploads::new(Path::new("unused").into()))
    }

    /// A `Submit` over `store` under the limits of `live`, its uploads in
    /// `uploads`.
    pub(crate) fn submit_under(
        self, store: Arc<dyn Storage>, live: Arc<Live>, uploads: Uploads,
    ) -> Submit {
        let live = Arc::new(RwLock::new(live));
        let counts = LineCounts::new(Arc::clone(&store), live, "node-a");
        Submit::new(
            store,
            uploads,
            Arc::new(counts),
            "node-a",
            "process-1",
            Duration::from_secs(30),
            Arc::new(self),
        )
    }
}
