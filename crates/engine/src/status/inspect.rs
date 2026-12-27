//! [`Inspect`]: what the tests read of an engine's tasks, results and
//! claims, beside what a client can read.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::slot::Slot;
use apollo_domain::task::Task;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;

use crate::admission::Admission;
use crate::scheduler::Scheduler;
use crate::uploads::Uploads;

/// How long [`Inspect`]'s waits wait.
const WAIT: Duration = Duration::from_secs(60);

/// The test reads of one engine (see
/// [`Engine::inspect`](crate::lifecycle::Engine::inspect)): its store as it
/// writes, the runs its scheduler holds, the places its tasks take, and its
/// upload folder.
pub(crate) struct Inspect {
    store: Arc<dyn Storage>,
    scheduler: Scheduler,
    admission: Admission,
    uploads: Uploads,
}

impl Inspect {
    pub(crate) fn new(
        store: Arc<dyn Storage>, scheduler: Scheduler, admission: Admission, uploads: Uploads,
    ) -> Self {
        Self {
            store,
            scheduler,
            admission,
            uploads,
        }
    }

    /// What runs the engine's tasks.
    pub(crate) fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    /// Tasks holding a place in admission.
    pub(crate) fn in_flight(&self) -> usize {
        self.admission.in_flight()
    }

    /// Waits until no task holds a place; panics after a minute.
    pub(crate) async fn in_flight_drops_to_zero(&self) {
        let deadline = Instant::now() + WAIT;
        while self.in_flight() > 0 {
            assert!(Instant::now() < deadline, "in_flight never returned to 0");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until no run goes on here and no FINISHED event is left
    /// undelivered: a run goes on for a moment after its task is stored
    /// finished, and a delivery writes its mark after the sink took the
    /// event. Panics after a minute.
    pub(crate) async fn idle(&self) {
        let deadline = Instant::now() + WAIT;
        loop {
            let undelivered = self.store.count_pending_events().await.unwrap();
            if self.runs() == 0 && undelivered == 0 {
                return;
            }
            assert!(Instant::now() < deadline, "the engine never went idle");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The runs going on here.
    pub(crate) fn runs(&self) -> usize {
        self.scheduler.runs().len()
    }

    /// The run slots taken, by a task that is being stored too.
    pub(crate) fn slots_busy(&self) -> usize {
        self.scheduler.run_slots().snapshot().both().1
    }

    /// Whether the run of `id` has lost its claim; `None` when there is none.
    pub(crate) fn run_lost(&self, id: &str) -> Option<bool> {
        self.scheduler.run_of(id).map(|run| run.lost())
    }

    /// A file of `bytes` in the upload folder, as a request stages one.
    pub(crate) fn stage(&self, bytes: &[u8]) -> PathBuf {
        let dir = self.uploads.dir();
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// The task `id` as stored.
    pub(crate) async fn task(&self, id: &str) -> Option<Task> {
        self.store.get_task(id).await.unwrap()
    }

    /// The task `id` once it has finished; panics after a minute.
    pub(crate) async fn finished(&self, id: &str) -> Task {
        let deadline = Instant::now() + WAIT;
        loop {
            let task = self.task(id).await;
            let task = task.unwrap_or_else(|| panic!("task {id} isn't stored"));
            if task.state.is_terminal() {
                return task;
            }
            assert!(Instant::now() < deadline, "task {id} never finished");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Every stored result of task `id`, in slot order.
    pub(crate) async fn results(&self, id: &str) -> Vec<(Slot, Update)> {
        self.store.results(id).await.unwrap()
    }
}
