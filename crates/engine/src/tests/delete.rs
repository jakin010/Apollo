//! Deleting tasks through the engine handle: the tombstone and its key, the
//! cached results of a video's texts, a run stopped, a delete that fails
//! halfway, and runs and submissions that meet a task deleted elsewhere.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, TaskState, WorkClass};
use apollo_domain::{Classification, Input, MediaKind, TextOutput, Url, Value};
use apollo_storage::dto::{TaskQuery, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished, StorageError};

use crate::error::EngineError;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::fail_finish::FailFinish;
use crate::testing::held_create::HeldCreate;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::recorder::Recorder;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::webhook::WebhookSink;

const WAIT: Duration = Duration::from_secs(60);

/// The tiny models' folders, the upload folder's base among them.
fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models in `folders`, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// The handle over `config` on `store`, its webhooks going to `sink`.
fn handle(config: Config, store: Arc<dyn Storage>, sink: Option<Arc<Recorder>>) -> Engine {
    let sink = sink.map(|sink| sink as Arc<dyn WebhookSink>);
    Engine::new(Arc::new(config), store, sink).unwrap()
}

/// Classify of the tiny image `seed` under the plan `classify`, as a unary
/// request's `data`, under `request_id` when given.
async fn submission(engine: &Engine, seed: u8, request_id: Option<&str>) -> ClassifySubmission {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, seed))
        .await
        .unwrap();
    ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: request_id.map(str::to_string),
        metadata: BTreeMap::from([("record".to_string(), "7".to_string())]),
        expected_blake3: None,
        expected_size: None,
    }
}

/// The files in the upload folder.
fn uploads(engine: &Engine) -> usize {
    std::fs::read_dir(engine.upload_dir()).map_or(0, Iterator::count)
}

/// Waits up to [`WAIT`] for `done`.
async fn until(mut done: impl AsyncFnMut() -> bool) -> bool {
    let deadline = Instant::now() + WAIT;
    while !done().await {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

async fn state(store: &dyn Storage, id: &str) -> TaskState {
    store.get_task(id).await.unwrap().unwrap().state
}

fn query(owner: &str, states: Vec<TaskState>) -> TaskQuery {
    TaskQuery {
        owner: Some(Some(owner.into())),
        states,
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_task_keeps_its_owner_and_request_id_and_refuses_its_key() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let folders = folders();
        let engine = handle(config(&folders, scratch, CLASSIFY), scratch.store(), None);
        let first = submission(&engine, 1, Some("order-7")).await;
        let id = engine
            .classify(first, Some("alice".into()))
            .await
            .unwrap()
            .id;
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        let inspect = engine.inspect();
        inspect.idle().await;
        assert_eq!(
            uploads(&engine),
            0,
            "a finished task's upload goes with its run"
        );

        let tomb = engine.delete_task(&id).await.unwrap();
        assert_eq!(tomb.state, TaskState::Deleted, "{name}");
        assert!(
            tomb.results.is_empty() && tomb.metadata.is_empty(),
            "{tomb:?}"
        );
        assert_eq!(tomb.request_id.as_deref(), Some("order-7"));
        assert_eq!(tomb.owner.as_deref(), Some("alice"));
        assert_eq!(uploads(&engine), 0, "the staged upload is removed");

        // The key is not run again: a resubmission is refused, and the
        // tombstone stays the key's task.
        let again = submission(&engine, 1, Some("order-7")).await;
        let refused = engine
            .classify(again, Some("alice".into()))
            .await
            .unwrap_err();
        assert!(
            matches!(&refused, EngineError::Precondition(m)
                if *m == format!("task `{id}` was deleted; use a new request_id")),
            "{name}: {refused}"
        );
        assert_eq!(uploads(&engine), 0, "the refused upload is removed");
        // Another owner's same key is another task.
        let other = submission(&engine, 1, Some("order-7")).await;
        let other = engine.classify(other, Some("bob".into())).await.unwrap();
        assert!(!other.existing);
        engine.wait_for(&other.id, WAIT).await.unwrap().unwrap();

        // Deleting again, or cancelling it, leaves it as it is.
        assert_eq!(engine.delete_task(&id).await.unwrap(), tomb);
        engine.cancel(&id).await.unwrap();
        assert_eq!(inspect.task(&id).await.unwrap(), tomb);
        assert!(matches!(
            engine.delete_task("missing").await,
            Err(EngineError::UnknownTask(_))
        ));

        // Listed only when asked for by state; counted in the metrics.
        let alice = engine.list_tasks(&query("alice", Vec::new())).await;
        assert!(alice.unwrap().tasks.is_empty(), "{name}");
        let deleted = engine
            .list_tasks(&query("alice", vec![TaskState::Deleted]))
            .await
            .unwrap();
        assert_eq!(deleted.tasks, [tomb]);
        let metrics = engine.metrics_text().await;
        assert!(
            metrics.contains("apollo_tasks{state=\"deleted\"} 1"),
            "{metrics}"
        );
        inspect.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_video_task_leaves_no_cached_result_of_its_frame_texts() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let folders = folders();
        let store = scratch.store();
        let engine = handle(
            config(&folders, scratch, CLASSIFY),
            Arc::clone(&store),
            None,
        );
        let task = Task::new("clip", TaskKind::Classify, "rev", RunProfile::Normal, None);
        let input = Input::Video(Url {
            main: "http://127.0.0.1:1/a.mp4".into(),
            fallback: None,
        });
        store.create_plain(&task, input, None).await;
        let text = TextOutput::from_frames([(0.0, "first caption"), (1.0, "second caption")]);
        let slot = Slot::Unit {
            unit: Unit::Part(0),
            step: "ocr".parse().unwrap(),
        };
        let read = Update {
            model: "ocr".parse().unwrap(),
            from_model: None,
            state: StepState::Done,
            value: Some(Value::Text(text.clone())),
            triggered: Vec::new(),
            content_hash: Some("video".into()),
            low_quality: false,
            mr1: None,
            complete: true,
            basis: None,
            error: None,
            retries: 0,
        };
        let unchecked = Fence::Unchecked;
        assert!(
            store
                .write_batch("clip", unchecked, &[(slot, read)])
                .await
                .unwrap()
        );
        let result = Value::Classification(Classification::default());
        for part in &text.parts {
            let hash = part.content_hash();
            assert!(
                store
                    .cache_store("clip", &hash, "toxicity", "sr1", &result, unchecked)
                    .await
                    .unwrap()
            );
        }
        let off = Delivery::Off;
        assert_eq!(
            store
                .finish_plain("clip", TaskState::Completed, None, unchecked, off)
                .await,
            Finished::Written
        );

        let tomb = engine.delete_task("clip").await.unwrap();
        assert_eq!(tomb.state, TaskState::Deleted, "{name}");
        for part in &text.parts {
            let entry = store
                .cache_lookup(&part.content_hash(), "toxicity", "sr1", 0)
                .await
                .unwrap();
            assert_eq!(entry, None, "{name}: {}", part.text);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_running_task_ends_its_watch_with_the_tombstone_and_sends_no_finished_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let folders = folders();
        let inner = scratch.store();
        let (store, gate) = Stalled::new(Arc::clone(&inner));
        let sink = Arc::new(Recorder::default());
        let config = config(&folders, scratch, CLASSIFY);
        let engine = handle(config, Arc::new(store), Some(Arc::clone(&sink)));
        // The run marks its task processing, then waits to write its step.
        gate.hold_call("write_batch");
        let classify = submission(&engine, 1, Some("r")).await;
        let id = engine.classify(classify, None).await.unwrap().id;
        assert!(
            until(async || state(inner.as_ref(), &id).await == TaskState::Processing).await,
            "{name}: the run started"
        );
        let inspect = engine.inspect();
        assert_eq!(inspect.run_lost(&id), Some(false));
        let mut watch = engine.watch(&id);
        let now = watch.next().await.unwrap().unwrap();
        assert_eq!(now.state, TaskState::Processing);

        let tomb = engine.delete_task(&id).await.unwrap();
        assert_eq!(tomb.state, TaskState::Deleted, "{name}");
        // The run stops at once and gives its place back.
        assert_ne!(inspect.run_lost(&id), Some(false), "{name}");
        assert_eq!(inspect.in_flight(), 0);
        assert_eq!(uploads(&engine), 0, "the upload is removed");
        // A watch yields the tombstone, and ends.
        let seen = tokio::time::timeout(WAIT, async {
            loop {
                let progress = watch.next().await.unwrap().expect("the tombstone");
                if progress.state != TaskState::Processing {
                    return progress;
                }
            }
        })
        .await
        .expect("the delete is announced");
        assert_eq!(seen.state, TaskState::Deleted, "{name}");
        assert!(watch.next().await.unwrap().is_none());

        // Its held write finds the claim gone: no step result, no cancelled
        // state, no FINISHED event.
        gate.release_call();
        inspect.idle().await;
        assert_eq!(inner.get_task(&id).await.unwrap().unwrap(), tomb, "{name}");
        assert!(inner.results(&id).await.unwrap().is_empty(), "{name}");
        assert!(inner.pending_events().await.unwrap().is_empty(), "{name}");
        assert!(sink.finished(&id).is_empty(), "{name}: a FINISHED event");
        assert_eq!(inspect.in_flight(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_that_fails_halfway_stops_the_run_and_can_be_repeated() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let folders = folders();
        let inner = scratch.store();
        let failing = FailFinish::new(Arc::clone(&inner), 0);
        failing
            .delete_failures
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let (store, gate) = Stalled::new(Arc::new(failing));
        let engine = handle(config(&folders, scratch, CLASSIFY), Arc::new(store), None);
        gate.hold_call("write_batch");
        let classify = submission(&engine, 1, None).await;
        let id = engine.classify(classify, None).await.unwrap().id;
        assert!(
            until(async || state(inner.as_ref(), &id).await == TaskState::Processing).await,
            "{name}: the run started"
        );
        let inspect = engine.inspect();

        let err = engine.delete_task(&id).await.unwrap_err();
        assert!(
            matches!(err, EngineError::Storage(StorageError::Contended(_))),
            "{name}: {err}"
        );
        // The task is a tombstone already: its run stops at once all the
        // same, and gives its place back.
        assert_ne!(inspect.run_lost(&id), Some(false), "{name}");
        assert_eq!(inspect.in_flight(), 0);
        gate.release_call();
        inspect.idle().await;
        assert!(inner.results(&id).await.unwrap().is_empty(), "{name}");

        let tomb = engine.delete_task(&id).await.unwrap();
        assert_eq!(tomb.state, TaskState::Deleted, "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_task_is_deleted_elsewhere_caches_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let folders = folders();
        let inner = scratch.store();
        let (store, gate) = Stalled::new(Arc::clone(&inner));
        let config = config(&folders, scratch, &format!("[cache]\n{CLASSIFY}"));
        let engine = handle(config, Arc::new(store), None);
        let sr1 = engine.live().workers.sr1("vit").unwrap().to_string();
        let content = blake3::hash(&ppm(8, 8, 7)).to_hex().to_string();
        let cached = async || {
            inner
                .cache_lookup(&content, "vit", &sr1, 0)
                .await
                .unwrap()
                .is_some()
        };

        // Held at its first storage call after it marked its step running;
        // the task is deleted straight in the database meanwhile, as another
        // instance would. This run hears nothing of it until it writes.
        gate.shut_after("write_batch", false);
        let classify = submission(&engine, 7, None).await;
        let id = engine.classify(classify, None).await.unwrap().id;
        assert!(
            until(async || gate.is_shut()).await,
            "{name}: the step started"
        );
        let deleted = inner.delete_task(&id).await.unwrap().unwrap();
        assert!(deleted.deleted_now);
        gate.open();
        let inspect = engine.inspect();
        inspect.idle().await;
        assert!(!cached().await, "{name}: the deleted content is cached");
        let tomb = inner.get_task(&id).await.unwrap().unwrap();
        assert_eq!(tomb.state, TaskState::Deleted);
        assert!(inner.results(&id).await.unwrap().is_empty());

        // Deleted between its result's write and the cache's: not cached
        // either.
        gate.hold_call("cache_store");
        let classify = submission(&engine, 7, None).await;
        let id = engine.classify(classify, None).await.unwrap().id;
        assert!(
            until(async || {
                let results = inner.results(&id).await.unwrap();
                results.iter().any(|(_, update)| update.state.is_finished())
            })
            .await,
            "{name}: the result was written"
        );
        inner.delete_task(&id).await.unwrap().unwrap();
        gate.release_call();
        inspect.idle().await;
        assert!(!cached().await, "{name}: the deleted content is cached");

        // The same content in a task that isn't deleted is cached.
        let classify = submission(&engine, 7, None).await;
        let id = engine.classify(classify, None).await.unwrap().id;
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        inspect.idle().await;
        assert!(cached().await, "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_submission_that_meets_a_deleted_task_while_storing_is_refused() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let folders = folders();
        let inner = scratch.store();
        let (store, release) = HeldCreate::new(Arc::clone(&inner), false);
        let engine = handle(config(&folders, scratch, CLASSIFY), Arc::new(store), None);
        let classify = submission(&engine, 1, Some("r")).await;
        let request_hash = classify.request_hash();
        let submitting = tokio::spawn({
            let engine = engine.clone();
            async move { engine.classify(classify, Some("alice".into())).await }
        });
        // It found no earlier task with its key, took its place, and waits
        // to store its own.
        let inspect = engine.inspect();
        assert!(until(async || inspect.in_flight() == 1).await, "{name}");
        // Meanwhile another instance stores the same request's task, and it
        // is deleted: its hash is gone, and the submission is refused for
        // the delete, not as other content.
        let mut earlier = Task::new(
            "earlier",
            TaskKind::Classify,
            "rev",
            RunProfile::Normal,
            Some("alice".into()),
        );
        earlier.request_id = Some("r".into());
        earlier.request_hash = Some(request_hash);
        let input = Input::Image(Url {
            main: "http://127.0.0.1:1/a.png".into(),
            fallback: None,
        });
        inner.create_plain(&earlier, input, None).await;
        inner.delete_task("earlier").await.unwrap().unwrap();

        release.add_permits(1);
        let err = submitting.await.unwrap().unwrap_err();
        assert!(
            matches!(&err, EngineError::Precondition(m)
                if m == "task `earlier` was deleted; use a new request_id"),
            "{name}: {err}"
        );
        inspect.in_flight_drops_to_zero().await;
        assert_eq!(uploads(&engine), 0, "the upload is removed");
        assert_eq!(state(inner.as_ref(), "earlier").await, TaskState::Deleted);
        assert_eq!(inspect.runs(), 0);
    })
    .await;
}
