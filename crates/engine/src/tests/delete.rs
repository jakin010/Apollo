use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{Input, ItemState, ModelState, TaskState};
use apollo_storage::{Fence, TaskQuery};

use crate::engine::blake3_hex;
use crate::testing::{
    Fixture, NSFW, Recorder, config_in, pdq_config, ppm, task, wait_terminal, wait_within,
};
use crate::{Engine, EngineError, Run, Submission};

#[tokio::test]
async fn a_deleted_task_leaves_a_tombstone_that_refuses_its_key() {
    let f = Fixture::with_config(NSFW).await;
    let upload = f.engine.staged_upload("deleted.bin");
    let mut earlier = task(
        "earlier",
        TaskState::Completed,
        ItemState::Completed,
        Some(upload.clone()),
    );
    earlier.request_id = Some("order-7".into());
    earlier.owner = Some("alice".into());
    earlier.metadata.insert("record".into(), "7".into());
    earlier.items[0].content_hash = Some("c1".into());
    let storage = f.storage.clone();
    storage.create_task(&earlier, None, None).await.unwrap();
    let output = apollo_domain::ModelOutput::Classification(Default::default());
    for content in ["c1", "c2"] {
        storage
            .cache_store("earlier", content, "m", "rev", &output, Fence::Unchecked)
            .await
            .unwrap();
    }
    let tomb = f.engine.delete_task("earlier").await.unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    assert!(tomb.items.is_empty() && tomb.metadata.is_empty());
    assert_eq!(tomb.request_id.as_deref(), Some("order-7"));
    assert_eq!(tomb.owner.as_deref(), Some("alice"));
    assert!(!upload.exists(), "the staged upload is removed");
    assert!(
        storage
            .cache_lookup("c1", "m", "rev", 0)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .cache_lookup("c2", "m", "rev", 0)
            .await
            .unwrap()
            .is_some()
    );
    // The key is not run again: a resubmission is refused (whatever it
    // holds), and the tombstone stays the key's task.
    let resubmit = Submission {
        request_id: Some("order-7".into()),
        ..Submission::local_file()
    };
    let err = f
        .engine
        .submit(resubmit.clone(), Some("alice".into()))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Precondition(m) if m == "task 'earlier' was deleted; use a new request_id"),
        "{err}"
    );
    assert_eq!(
        f.engine
            .find_request_settled(Some("alice"), "order-7")
            .await
            .unwrap()
            .as_deref(),
        Some("earlier")
    );
    // Another owner's same key is another task.
    let other = f.engine.submit(resubmit, Some("bob".into())).await.unwrap();
    assert!(!other.existing);

    // Deleting again, or cancelling it, leaves it as it is.
    assert_eq!(f.engine.delete_task("earlier").await.unwrap(), tomb);
    f.engine.cancel("earlier").await.unwrap();
    assert_eq!(f.engine.get_task("earlier").await.unwrap().unwrap(), tomb);
    assert!(matches!(
        f.engine.delete_task("missing").await,
        Err(EngineError::UnknownTask(_))
    ));

    // Listed only when asked for by name; counted in the status.
    let alice = TaskQuery {
        owner: Some(Some("alice".into())),
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    };
    assert!(f.engine.list_tasks(&alice).await.unwrap().tasks.is_empty());
    let deleted = f
        .engine
        .list_tasks(&TaskQuery {
            states: vec![TaskState::Deleted],
            ..alice
        })
        .await
        .unwrap();
    assert_eq!(deleted.tasks, [tomb]);
    assert_eq!(f.engine.status().await.stored.unwrap().tasks.deleted, 1);
    let metrics = f.engine.metrics_text().await;
    assert!(
        metrics.contains("apollo_tasks{state=\"deleted\"} 1"),
        "{metrics}"
    );
}

#[tokio::test]
async fn deleting_a_running_task_stops_it_with_no_webhook() {
    let sink = Arc::new(Recorder::default());
    let f = Fixture::with_sink("[app]\nmax_concurrent = 1\n", sink.clone()).await;
    let (engine, storage) = (f.engine, f.storage);
    // The only slot is taken, so the item waits for it.
    let slot = engine.inner.gate.clone().acquire(0).await;
    let input = engine.upload(b"bytes");
    let Input::Bytes { path, .. } = &input else {
        unreachable!()
    };
    let path = path.clone();
    let id = engine
        .submit(
            Submission {
                input,
                request_id: Some("r".into()),
                ..Submission::local_file()
            },
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(
        wait_within(Duration::from_secs(5), || engine.inner.gate.snapshot().2
            == 1)
        .await,
        "the item waits for the slot"
    );
    assert_eq!(engine.run_lost(&id), Some(false));
    assert!(engine.inner.uploads.lock().unwrap().contains(&path));
    let mut watch = engine.watch(&id);
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Processing
    );

    let tomb = engine.delete_task(&id).await.unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    // A watch yields the tombstone, and ends.
    let seen = tokio::time::timeout(Duration::from_secs(1), watch.next())
        .await
        .expect("the delete is announced")
        .unwrap()
        .unwrap();
    assert_eq!(seen, tomb);
    assert!(watch.next().await.unwrap().is_none());
    // The run stops at once, gives its place back and writes nothing more:
    // no cancelled state, no finished webhook.
    engine.in_flight_drops_to_zero().await;
    assert!(
        wait_within(Duration::from_secs(5), || engine.run_lost(&id).is_none()).await,
        "the run ended"
    );
    assert!(!path.exists(), "the upload is removed");
    assert!(engine.inner.uploads.lock().unwrap().is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(storage.get_task(&id).await.unwrap().unwrap(), tomb);
    assert!(storage.items_pending_webhook().await.unwrap().is_empty());
    assert!(
        !sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|(_, task, _)| *task == id),
        "no event for a deleted task"
    );
    drop(slot);
    assert_eq!(engine.inner.gate.snapshot(), (1, 0, 0));
    // Its key isn't run again.
    let again = engine
        .submit(
            Submission {
                request_id: Some("r".into()),
                ..Submission::local_file()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(again, EngineError::Precondition(_)), "{again}");
}

#[tokio::test]
async fn a_run_whose_task_was_deleted_elsewhere_removes_its_upload() {
    let f = Fixture::new().await;
    let upload = f.engine.staged_upload("elsewhere.bin");
    let token = "mine";
    f.storage
        .create_task(
            &task(
                "t",
                TaskState::Queued,
                ItemState::Queued,
                Some(upload.clone()),
            ),
            Some(&f.engine.lease(token)),
            None,
        )
        .await
        .unwrap();
    // Another instance deletes it, straight in the database, before this
    // run starts: the start finds the claim gone.
    f.storage.delete_task("t").await.unwrap().unwrap();
    assert!(upload.exists());
    let run = f
        .engine
        .register("t", token.into(), Instant::now())
        .unwrap();
    let task = task(
        "t",
        TaskState::Queued,
        ItemState::Queued,
        Some(upload.clone()),
    );
    let reservations = vec![f.engine.reserve_resumed(&["m".into()])];
    f.engine.run_task(task, run, reservations).await;
    assert!(
        !upload.exists(),
        "the run removes the deleted task's upload"
    );
    assert_eq!(
        f.storage.get_task("t").await.unwrap().unwrap().state,
        TaskState::Deleted
    );
}

#[tokio::test]
async fn a_run_that_ends_after_its_task_was_deleted_caches_nothing_and_removes_its_upload() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(store), None).unwrap();
    let key = engine.cache_key("hash").unwrap();
    let content = blake3_hex(&ppm(64, 64, 7));
    let submit = |input: Input| Submission {
        input,
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let cached = || async {
        sqlite
            .cache_lookup(&content, "hash", &key, 0)
            .await
            .unwrap()
            .is_some()
    };
    let path_of = |input: &Input| match input {
        Input::Bytes { path, .. } => path.clone(),
        _ => unreachable!(),
    };

    // Held at its first storage call after the model started; the task is
    // deleted straight in the database meanwhile, as another instance would.
    let input = engine.upload(&ppm(64, 64, 7));
    let path = path_of(&input);
    gate.shut_after("upsert_model_result", false);
    let id = engine.submit(submit(input), None).await.unwrap().id;
    assert!(
        wait_within(Duration::from_secs(10), || gate.is_shut()).await,
        "the model started"
    );
    let deleted = sqlite.delete_task(&id).await.unwrap().unwrap();
    assert_eq!(deleted.uploads, std::slice::from_ref(&path));
    assert!(path.exists(), "its run still has it");
    // This run never hears that its claim is gone: it just finishes.
    assert_eq!(engine.run_lost(&id), Some(false));
    gate.open();
    assert!(
        wait_within(Duration::from_secs(10), || engine.run_lost(&id).is_none()
            && !path.exists())
        .await,
        "the run ended and removed the upload"
    );
    assert!(!cached().await, "the deleted content is not cached again");
    let tomb = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    assert!(tomb.items.is_empty());

    // Deleted between its result's write and the cache's: not cached either.
    let input = engine.upload(&ppm(64, 64, 7));
    gate.hold_call("cache_store");
    let id = engine.submit(submit(input), None).await.unwrap().id;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let task = sqlite.get_task(&id).await.unwrap().unwrap();
        if task.items[0].results["hash"].state == ModelState::Done {
            break;
        }
        assert!(Instant::now() < deadline, "no result: {task:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sqlite.delete_task(&id).await.unwrap().unwrap();
    gate.release_call();
    assert!(
        wait_within(Duration::from_secs(10), || engine.run_lost(&id).is_none()).await,
        "the run ended"
    );
    assert!(!cached().await, "the deleted content is not cached again");

    // The same content in a task that isn't deleted is cached.
    let input = engine.upload(&ppm(64, 64, 7));
    let id = engine.submit(submit(input), None).await.unwrap().id;
    wait_terminal(&sqlite, &id).await;
    assert!(cached().await);
}

#[tokio::test]
async fn a_delete_that_fails_halfway_stops_the_run_and_can_be_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &format!("[app]\nmax_concurrent = 1\n{NSFW}"));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let failing = crate::testing::FailFinish::new(sqlite.clone(), 0);
    failing
        .delete_failures
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let engine = Engine::new(Arc::new(config), Arc::new(failing), None).unwrap();
    let slot = engine.inner.gate.clone().acquire(0).await;
    let input = engine.upload(b"bytes");
    let Input::Bytes { path, .. } = input.clone() else {
        unreachable!()
    };
    let submission = Submission {
        input,
        ..Submission::local_file()
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    assert!(
        wait_within(Duration::from_secs(5), || engine.inner.gate.snapshot().2
            == 1)
        .await,
        "the item waits for the slot"
    );
    let err = engine.delete_task(&id).await.unwrap_err();
    assert!(
        matches!(
            err,
            EngineError::Storage(apollo_storage::StorageError::Contended(_))
        ),
        "{err}"
    );
    // The run still stops at once, and takes its upload along.
    assert!(
        wait_within(Duration::from_secs(5), || engine.run_lost(&id).is_none()
            && !path.exists())
        .await,
        "the run ended"
    );
    let tomb = engine.delete_task(&id).await.unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    drop(slot);
}

#[tokio::test]
async fn no_webhook_event_is_sent_for_a_deleted_task() {
    let sink = Arc::new(Recorder::default());
    let dir = tempfile::tempdir().unwrap();
    let webhook = "[webhook]\nurl = \"http://127.0.0.1:1\"\n";
    let config = config_in(&dir, &format!("{webhook}{NSFW}"));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(store), Some(sink.clone())).unwrap();
    let events = |id: &str| {
        let events = sink.0.lock().unwrap();
        events.iter().filter(|(_, task, _)| task == id).count()
    };

    // Finished, then deleted before its events go out.
    for id in ["kept", "gone"] {
        let t = task(id, TaskState::Completed, ItemState::Completed, None);
        sqlite.create_task(&t, None, None).await.unwrap();
    }
    engine.delete_task("gone").await.unwrap();
    for id in ["kept", "gone"] {
        engine.notify_item_change(id, 0).await;
        engine.deliver_webhook(id, 0).await;
    }
    assert!(
        wait_within(Duration::from_secs(5), || events("kept") == 1).await,
        "a task that isn't deleted has its event"
    );
    assert_eq!(events("gone"), 0);

    // Deleted while the delivery brings the task's state up to date.
    let t = task("late", TaskState::Processing, ItemState::Completed, None);
    sqlite.create_task(&t, None, None).await.unwrap();
    gate.shut_after("set_task_state", false);
    let sender = engine.clone();
    let delivery = tokio::spawn(async move { sender.deliver_webhook("late", 0).await });
    assert!(
        wait_within(Duration::from_secs(5), || gate.is_shut()).await,
        "the delivery finishes the task first"
    );
    sqlite.delete_task("late").await.unwrap().unwrap();
    gate.open();
    tokio::time::timeout(Duration::from_secs(5), delivery)
        .await
        .expect("the delivery ends")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(events("late"), 0);
}

#[tokio::test]
async fn a_submission_that_meets_a_deleted_task_while_storing_is_refused() {
    let (f, release) = Fixture::held(false).await;
    let (engine, storage) = (f.engine, f.storage);
    let submitting = {
        let engine = engine.clone();
        tokio::spawn(async move {
            let submission = Submission {
                request_id: Some("r".into()),
                ..Submission::local_file()
            };
            engine.submit(submission, Some("alice".into())).await
        })
    };
    // It found no earlier task with its key, and waits to store its own.
    for _ in 0..200 {
        if engine.status().await.items_in_flight == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(engine.status().await.items_in_flight, 1);
    // Meanwhile another instance stores the key's task, and it is deleted.
    let id = crate::engine::request_task_id(Some("alice"), "r");
    let mut earlier = task(&id, TaskState::Completed, ItemState::Completed, None);
    earlier.owner = Some("alice".into());
    earlier.request_id = Some("r".into());
    storage.create_task(&earlier, None, None).await.unwrap();
    storage.delete_task(&id).await.unwrap().unwrap();

    release.add_permits(1);
    let err = submitting.await.unwrap().unwrap_err();
    assert!(
        matches!(&err, EngineError::Precondition(m)
            if *m == format!("task '{id}' was deleted; use a new request_id")),
        "{err}"
    );
    engine.in_flight_drops_to_zero().await;
    assert_eq!(
        storage.get_task(&id).await.unwrap().unwrap().state,
        TaskState::Deleted
    );
}
