//! Shared helpers of the scheduler's tests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::slot::Slot;
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, WorkClass};
use apollo_domain::{Input, MediaKind};
use apollo_storage::Lease;
use apollo_storage::dto::TaskInput;
use apollo_storage::store::Storage;

use crate::admission::Admission;
use crate::live::Live;
use crate::scheduler::Scheduler;
use crate::testing::config::CLASSIFY;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::RECORDER_TARGET;
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;

pub(super) const NODE: &str = "node-a";
pub(super) const OTHER_NODE: &str = "node-b";
pub(super) const PROCESS: &str = "process-1";
pub(super) const LONG: Duration = Duration::from_secs(60);

/// The tiny vit's snapshot with the plan `classify` (and `extra` config),
/// shared, and its folders.
pub(super) fn tiny(extra: &str) -> (Arc<Live>, TinyFolders) {
    TinyLive::new(&format!("{extra}\n{CLASSIFY}")).into_shared()
}

pub(super) fn uploads(folders: &TinyFolders) -> PathBuf {
    let dir = folders.dir().join("uploads");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn scheduler(
    store: Arc<dyn Storage>, live: &Arc<Live>, folders: &TinyFolders, node: &str, ttl: Duration,
) -> Scheduler {
    Scheduler::new(
        store,
        Arc::clone(live),
        Admission::default(),
        uploads(folders),
        node,
        PROCESS,
        ttl,
    )
}

/// A binary PPM image the tiny vit classifies.
pub(super) fn ppm(seed: u32) -> Vec<u8> {
    let mut bytes = b"P6\n8 8\n255\n".to_vec();
    bytes.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + seed * 101) as u8));
    bytes
}

/// Stores the plan `classify` of `live` as a revision, and the task `id`
/// running it over an upload, claimed with `lease` (none: nobody holds it)
/// and pinned to `pin`.
pub(super) async fn plant(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, lease: Option<&Lease<'_>>,
    pin: Option<&str>,
) -> Task {
    plant_plan(store, live, folders, id, "classify", lease, pin).await
}

/// Stores the plan `plan` of `live` as a revision, and the task `id`
/// running it, as [`plant`] does.
pub(super) async fn plant_plan(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, plan: &str,
    lease: Option<&Lease<'_>>, pin: Option<&str>,
) -> Task {
    let revision = put_plan(store, live, plan).await;
    plant_revision(store, folders, id, &revision, lease, pin).await
}

/// [`plant`] for a bulk task, pinned to no node.
pub(super) async fn plant_bulk(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, lease: Option<&Lease<'_>>,
) -> Task {
    let revision = put_plan(store, live, "classify").await;
    let task = Task {
        class: WorkClass::Bulk,
        ..Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None)
    };
    plant_task(store, folders, task, lease, None).await
}

/// Stores the plan `plan` of `live` and returns its revision.
async fn put_plan(store: &dyn Storage, live: &Live, plan: &str) -> String {
    let plan = live.catalog.plan(plan).unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    revision
}

/// The task `id` running the revision `revision`, which may not be stored.
pub(super) async fn plant_revision(
    store: &dyn Storage, folders: &TinyFolders, id: &str, revision: &str,
    lease: Option<&Lease<'_>>, pin: Option<&str>,
) -> Task {
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    plant_task(store, folders, task, lease, pin).await
}

/// Stores `task` over an upload.
async fn plant_task(
    store: &dyn Storage, folders: &TinyFolders, task: Task, lease: Option<&Lease<'_>>,
    pin: Option<&str>,
) -> Task {
    let path = uploads(folders).join(format!("{}.ppm", task.id));
    std::fs::write(&path, ppm(task.id.len() as u32)).unwrap();
    let input = Input::Bytes {
        path,
        kind: MediaKind::Image,
    };
    store
        .create_task(&task, &TaskInput::new(input), None, lease, pin)
        .await
        .unwrap();
    task
}

/// Waits up to `limit` for `done`.
pub(super) async fn until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

/// The task `id` once it finished; fails after 30 seconds.
pub(super) async fn finished(store: &dyn Storage, id: &str) -> Task {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let task = store.get_task(id).await.unwrap().unwrap();
        if task.state.is_terminal() {
            return task;
        }
        assert!(Instant::now() < deadline, "task {id} never finished");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until `scheduler` runs nothing.
pub(super) async fn idle(scheduler: &Scheduler) {
    assert!(
        until(Duration::from_secs(30), || scheduler.runs().is_empty()).await,
        "the runs never ended"
    );
}

/// The states of `id`'s stored results, by step.
pub(super) async fn result_states(store: &dyn Storage, id: &str) -> BTreeMap<String, StepState> {
    store
        .results(id)
        .await
        .unwrap()
        .into_iter()
        .map(|(Slot::Unit { step, .. }, update)| (step.to_string(), update.state))
        .collect()
}

/// `inner` behind a [`Stalled`] store, reported as shared when `shared`.
pub(super) fn stalled(inner: Arc<dyn Storage>, shared: bool) -> (Arc<dyn Storage>, StallGate) {
    let (store, gate) = if shared {
        Stalled::new_shared(inner)
    } else {
        Stalled::new(inner)
    };
    (Arc::new(store), gate)
}

/// The scratch store as a database several instances share: SurrealDB as
/// it is, SQLite reported as shared, so claims take only the tasks nobody
/// holds, as on SurrealDB.
pub(super) fn shared_store(scratch: &Scratch) -> (Arc<dyn Storage>, StallGate) {
    stalled(scratch.store(), true)
}

/// The tiny vit's snapshot with the plan `classify`, webhooks going to the
/// [`Recorder`]'s receiver, shared, and its folders.
pub(super) fn tiny_with_webhooks() -> (Arc<Live>, TinyFolders) {
    let mut tiny = TinyLive::new(CLASSIFY);
    tiny.live.webhook_target = Some(RECORDER_TARGET.to_string());
    tiny.into_shared()
}
