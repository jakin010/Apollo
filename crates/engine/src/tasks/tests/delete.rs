//! Deleting tasks: the tombstone, a run here stopped, and the upload staged
//! here and the cache entries removed.

use std::sync::Arc;

use apollo_domain::task::{RunProfile, Task, TaskKind, TaskState};
use apollo_domain::{Input, MediaKind};
use apollo_storage::testing::StorageTestExt;

use super::fixture::{NODE, finished, idle, node, plant, ppm, processing, stalled, tiny};
use crate::error::EngineError;
use crate::testing::store::Scratch;

#[tokio::test]
async fn a_delete_of_a_running_task_stops_its_run_with_no_cancelled_state_and_no_finished_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let upload = plant(inner.as_ref(), &live, &folders, "doomed", None).await;
        let (scheduler, tasks) = node(store, Arc::clone(&inner), &live, &folders, NODE);
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["doomed"]);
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
        assert!(
            scheduler.claims().waiting_to_give_back().is_empty(),
            "nothing to hand back"
        );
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
        assert_eq!(scheduler.pass().await, ["cached"]);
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
    store.create_plain(&task, input, None).await;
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
async fn a_deleted_waiting_task_is_gone_at_once_and_its_upload_too() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let kept = plant(store.as_ref(), &live, &folders, "kept", None).await;
        let upload = plant(store.as_ref(), &live, &folders, "waits", None).await;
        // One whose cancel was asked, and that nobody has ended yet.
        plant(store.as_ref(), &live, &folders, "asked", None).await;
        assert!(store.request_cancel("asked").await.unwrap().is_stored());
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        let name = scratch.name();
        for id in ["waits", "asked"] {
            let tombstone = tasks.delete(&live, id).await.unwrap();
            assert_eq!(tombstone.state, TaskState::Deleted, "{name} {id}");
        }
        assert!(!upload.exists(), "{name}: its upload");
        assert!(kept.exists(), "{name}: another task's");

        // Nobody takes them or ends them.
        scheduler.clean_up_once().await;
        assert_eq!(scheduler.pass().await, ["kept"], "{name}");
        finished(store.as_ref(), "kept").await;
        idle(&scheduler).await;
        for id in ["waits", "asked"] {
            let task = store.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Deleted, "{name} {id}");
        }
        assert!(store.pending_events().await.unwrap().is_empty(), "{name}");
    })
    .await;
}
