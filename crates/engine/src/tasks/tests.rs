//! Cancelling and deleting tasks, run here and by another scheduler on the
//! same database.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::task::{RunProfile, Task, TaskKind, TaskState};
use apollo_domain::{Input, MediaKind};
use apollo_storage::Lease;
use apollo_storage::dto::TaskInput;
use apollo_storage::store::Storage;

use super::Tasks;
use crate::admission::Admission;
use crate::error::EngineError;
use crate::live::Live;
use crate::scheduler::Scheduler;
use crate::testing::config::CLASSIFY;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::uploads::Uploads;

const NODE: &str = "node-a";
const OTHER_NODE: &str = "node-b";
const PROCESS: &str = "process-1";
const LONG: Duration = Duration::from_secs(60);

/// The tiny vit's snapshot with the plan `classify` (and `extra` config),
/// shared, and its folders.
fn tiny(extra: &str) -> (Arc<Live>, TinyFolders) {
    TinyLive::new(&format!("{extra}\n{CLASSIFY}")).into_shared()
}

fn uploads(folders: &TinyFolders) -> Uploads {
    let dir = folders.dir().join("uploads");
    std::fs::create_dir_all(&dir).unwrap();
    Uploads::new(dir)
}

/// A node on `store`: its scheduler, and its tasks acting on `tasks_store`
/// (the same database).
fn node(
    store: Arc<dyn Storage>, tasks_store: Arc<dyn Storage>, live: &Arc<Live>,
    folders: &TinyFolders, node: &str,
) -> (Scheduler, Tasks) {
    let uploads = uploads(folders);
    let scheduler = Scheduler::new(
        store,
        Arc::clone(live),
        Admission::default(),
        uploads.dir().to_path_buf(),
        node,
        PROCESS,
        LONG,
    );
    let tasks = Tasks::new(tasks_store, scheduler.clone(), uploads);
    (scheduler, tasks)
}

/// A binary PPM image the tiny vit classifies.
fn ppm(seed: u32) -> Vec<u8> {
    let mut bytes = b"P6\n8 8\n255\n".to_vec();
    bytes.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + seed * 101) as u8));
    bytes
}

/// Stores the plan `classify` of `live` as a revision, and the task `id`
/// running it over an upload staged in the folders' upload folder, claimed
/// with `lease` (none: nobody holds it). Returns the upload's path.
async fn plant(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, lease: Option<&Lease<'_>>,
) -> PathBuf {
    let plan = live.catalog.plan("classify").unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    let path = uploads(folders).dir().join(format!("{id}.ppm"));
    std::fs::write(&path, ppm(id.len() as u32)).unwrap();
    let input = Input::Bytes {
        path: path.clone(),
        kind: MediaKind::Image,
    };
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    store
        .create_task(&task, &TaskInput::new(input), lease, None)
        .await
        .unwrap();
    path
}

/// `inner` behind a [`Stalled`] store, reported as shared when `shared`.
fn stalled(inner: Arc<dyn Storage>, shared: bool) -> (Arc<dyn Storage>, StallGate) {
    let (store, gate) = if shared {
        Stalled::new_shared(inner)
    } else {
        Stalled::new(inner)
    };
    (Arc::new(store), gate)
}

/// Waits up to 30 seconds for `done`.
async fn until(mut done: impl AsyncFnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done().await {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

async fn state(store: &dyn Storage, id: &str) -> TaskState {
    store.get_task(id).await.unwrap().unwrap().state
}

/// The task `id` once it finished; fails after 30 seconds.
async fn finished(store: &dyn Storage, id: &str) -> Task {
    assert!(
        until(async || state(store, id).await.is_terminal()).await,
        "task {id} never finished"
    );
    store.get_task(id).await.unwrap().unwrap()
}

/// Waits until `scheduler` runs nothing.
async fn idle(scheduler: &Scheduler) {
    assert!(
        until(async || scheduler.runs().is_empty()).await,
        "the runs never ended"
    );
}

/// Waits until the run of `id` has marked its task processing.
async fn processing(store: &dyn Storage, id: &str) {
    assert!(
        until(async || state(store, id).await == TaskState::Processing).await,
        "task {id} never started"
    );
}

#[tokio::test]
async fn a_cancel_of_a_running_task_fires_its_runs_token_and_the_task_ends_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "running", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        // The run's first result write waits.
        gate.hold_call("write_batch");
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["running"]);
        let run = scheduler.run_of("running").expect("the run");
        processing(inner.as_ref(), "running").await;
        assert_eq!(scheduler.admission().in_flight(), 1);

        tasks.cancel(&live, "running").await.unwrap();
        assert!(run.cancel.is_cancelled(), "{}", scratch.name());
        assert!(!run.lost(), "a cancel keeps the claim");
        assert_eq!(
            scheduler.admission().in_flight(),
            0,
            "its places are given back"
        );

        gate.release_call();
        let task = finished(inner.as_ref(), "running").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert_eq!(task.error, None);
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
        // Cancelling it again changes nothing.
        tasks.cancel(&live, "running").await.unwrap();
        assert_eq!(state(inner.as_ref(), "running").await, TaskState::Cancelled);
    })
    .await;
}

#[tokio::test]
async fn a_cancel_of_a_finished_or_deleted_task_is_a_no_op_and_of_an_unknown_one_an_error() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "done", None).await;
        plant(store.as_ref(), &live, &folders, "gone", None).await;
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        assert_eq!(scheduler.claim_pass().await.unwrap().len(), 2);
        let task = finished(store.as_ref(), "done").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        idle(&scheduler).await;

        tasks.cancel(&live, "done").await.unwrap();
        let after = store.get_task("done").await.unwrap().unwrap();
        assert_eq!(after.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(after.finished_at, task.finished_at);
        tasks.delete(&live, "gone").await.unwrap();
        tasks.cancel(&live, "gone").await.unwrap();
        assert_eq!(state(store.as_ref(), "gone").await, TaskState::Deleted);

        let unknown = tasks.cancel(&live, "missing").await;
        assert!(
            matches!(unknown, Err(EngineError::UnknownTask(ref id)) if id == "missing"),
            "{unknown:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_cancel_before_the_run_starts_here_finishes_the_task_without_running_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "early", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        // The run's start write waits.
        gate.hold_call("set_task_state");
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["early"]);
        let run = scheduler.run_of("early").expect("the run");
        assert!(!run.started());

        tasks.cancel(&live, "early").await.unwrap();
        assert!(run.cancel.is_cancelled(), "{}", scratch.name());
        gate.release_call();
        let task = finished(inner.as_ref(), "early").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert!(
            inner.results("early").await.unwrap().is_empty(),
            "the plan ran"
        );
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_cancel_through_another_scheduler_stops_the_run_at_its_next_renewal() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (shared_a, _gate_a) = stalled(Arc::clone(&inner), true);
        let (shared_b, gate_b) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "elsewhere", None).await;
        let (scheduler_a, tasks_a) = node(Arc::clone(&shared_a), shared_a, &live, &folders, NODE);
        let (scheduler_b, _tasks_b) =
            node(shared_b, Arc::clone(&inner), &live, &folders, OTHER_NODE);
        gate_b.hold_call("write_batch");
        assert_eq!(scheduler_b.claim_pass().await.unwrap(), ["elsewhere"]);
        let run = scheduler_b.run_of("elsewhere").expect("B's run");
        processing(inner.as_ref(), "elsewhere").await;

        tasks_a.cancel(&live, "elsewhere").await.unwrap();
        assert!(scheduler_a.run_of("elsewhere").is_none());
        assert!(
            !run.cancel.is_cancelled(),
            "B learns of it only at its renewal"
        );
        scheduler_b.renew().await;
        assert!(run.cancel.is_cancelled(), "{}", scratch.name());
        assert!(!run.lost());

        gate_b.release_call();
        let task = finished(inner.as_ref(), "elsewhere").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler_b).await;
        assert_eq!(scheduler_b.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_cancel_before_another_scheduler_claims_the_task_finishes_it_without_running_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (shared_a, _gate_a) = stalled(Arc::clone(&inner), true);
        let (shared_b, _gate_b) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "unclaimed", None).await;
        let (_scheduler_a, tasks_a) = node(Arc::clone(&shared_a), shared_a, &live, &folders, NODE);
        let (scheduler_b, _tasks_b) =
            node(shared_b, Arc::clone(&inner), &live, &folders, OTHER_NODE);

        tasks_a.cancel(&live, "unclaimed").await.unwrap();
        assert_eq!(
            state(inner.as_ref(), "unclaimed").await,
            TaskState::Queued,
            "the run finishes it"
        );
        assert_eq!(scheduler_b.claim_pass().await.unwrap(), ["unclaimed"]);
        let task = finished(inner.as_ref(), "unclaimed").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert!(
            inner.results("unclaimed").await.unwrap().is_empty(),
            "the plan ran"
        );
        idle(&scheduler_b).await;
        assert_eq!(scheduler_b.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_delete_of_a_running_task_stops_its_run_with_no_cancelled_state_and_no_finished_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let upload = plant(inner.as_ref(), &live, &folders, "doomed", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        gate.hold_call("write_batch");
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["doomed"]);
        let run = scheduler.run_of("doomed").expect("the run");
        processing(inner.as_ref(), "doomed").await;

        let tombstone = tasks.delete(&live, "doomed").await.unwrap();
        assert_eq!(tombstone.id, "doomed");
        assert_eq!(tombstone.state, TaskState::Deleted, "{}", scratch.name());
        assert!(run.lost(), "{}", scratch.name());
        assert!(run.cancel.is_cancelled());
        assert_eq!(
            scheduler.admission().in_flight(),
            0,
            "its places are given back"
        );
        assert!(!upload.exists(), "its upload staged here is removed");

        gate.release_call();
        idle(&scheduler).await;
        let task = inner.get_task("doomed").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Deleted, "{}", scratch.name());
        assert!(
            inner.results("doomed").await.unwrap().is_empty(),
            "a write of the stopped run landed"
        );
        assert!(
            inner.pending_events().await.unwrap().is_empty(),
            "a FINISHED event was written"
        );
        assert!(scheduler.to_hand_back().is_empty(), "nothing to hand back");
        assert_eq!(scheduler.admission().in_flight(), 0);

        // A second delete returns the tombstone again.
        let again = tasks.delete(&live, "doomed").await.unwrap();
        assert_eq!(again.state, TaskState::Deleted);
        assert_eq!(again.created_at, tombstone.created_at);
        let unknown = tasks.delete(&live, "missing").await;
        assert!(
            matches!(unknown, Err(EngineError::UnknownTask(ref id)) if id == "missing"),
            "{unknown:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_delete_removes_the_cache_entries_made_from_the_tasks_content_and_its_upload() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("[cache]");
        let store = scratch.store();
        let upload = plant(store.as_ref(), &live, &folders, "cached", None).await;
        let content = blake3::hash(&std::fs::read(&upload).unwrap())
            .to_hex()
            .to_string();
        let sr1 = live.workers.sr1("vit").unwrap().to_string();
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["cached"]);
        let task = finished(store.as_ref(), "cached").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        idle(&scheduler).await;
        let entry = store.cache_lookup(&content, "vit", &sr1, 0).await.unwrap();
        assert!(entry.is_some(), "{}", scratch.name());

        let tombstone = tasks.delete(&live, "cached").await.unwrap();
        assert_eq!(tombstone.state, TaskState::Deleted);
        let entry = store.cache_lookup(&content, "vit", &sr1, 0).await.unwrap();
        assert_eq!(entry, None, "{}", scratch.name());
        assert!(!upload.exists());
        assert!(store.results("cached").await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_delete_leaves_an_upload_outside_this_nodes_upload_folder() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let elsewhere = folders.dir().join("elsewhere.ppm");
    std::fs::write(&elsewhere, ppm(1)).unwrap();
    let task = Task::new(
        "outside",
        TaskKind::Classify,
        "rev",
        RunProfile::Normal,
        None,
    );
    let input = Input::Bytes {
        path: elsewhere.clone(),
        kind: MediaKind::Image,
    };
    store
        .create_task(&task, &TaskInput::new(input), None, None)
        .await
        .unwrap();
    let (_scheduler, tasks) = node(
        Arc::clone(&store),
        Arc::clone(&store),
        &live,
        &folders,
        NODE,
    );

    tasks.delete(&live, "outside").await.unwrap();
    assert!(
        elsewhere.exists(),
        "a file outside the upload folder was removed"
    );
}

#[tokio::test]
async fn a_cancel_or_delete_gives_back_the_places_of_a_task_held_here_that_is_not_running() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let lease = Lease::new("submitted", NODE, PROCESS, LONG);
        for id in ["to-cancel", "to-delete"] {
            plant(store.as_ref(), &live, &folders, id, Some(&lease)).await;
        }
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        let admission = scheduler.admission();
        for id in ["to-cancel", "to-delete"] {
            admission.hold(id, admission.admit_resumed(&["vit".to_string()]));
        }
        assert_eq!(admission.in_flight(), 2);

        tasks.cancel(&live, "to-cancel").await.unwrap();
        assert_eq!(admission.in_flight(), 1, "{}", scratch.name());
        assert!(!admission.release("to-cancel"), "released already");
        tasks.delete(&live, "to-delete").await.unwrap();
        assert_eq!(admission.in_flight(), 0, "{}", scratch.name());
        assert!(!admission.release("to-delete"), "released already");
    })
    .await;
}
