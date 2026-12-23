use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use apollo_storage::store::Storage;

use crate::admission::Admission;
use crate::submit::{Claim, RunsSubmitted, Submit};
use crate::uploads::Uploads;

/// Leaves the tasks submitted unrun, for tests that look at the submission
/// alone.
pub(crate) struct Unrun;

impl RunsSubmitted for Unrun {
    fn run_submitted(&self, _task_id: &str, _claim: Claim) {}

    fn give_up(&self, _task_id: &str, _token: String) {}
}

impl Unrun {
    /// A `Submit` over `store` for tests that stage no uploads.
    pub(crate) fn submit_to(store: Arc<dyn Storage>) -> Submit {
        Submit::new(
            store,
            Uploads::new(Path::new("unused").into()),
            Admission::default(),
            "node-a",
            "process-1",
            Duration::from_secs(30),
            Arc::new(Self),
        )
    }
}
