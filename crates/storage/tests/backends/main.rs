//! One storage contract, run against every backend.
//!
//! SQLite always runs (against a temp file). SurrealDB runs when
//! `APOLLO_TEST_SURREAL_URL` is set (e.g. `ws://127.0.0.1:8000`), with optional
//! `APOLLO_TEST_SURREAL_USER` / `APOLLO_TEST_SURREAL_PASS`; otherwise it is
//! skipped — unless `APOLLO_TEST_REQUIRE_SURREAL` is set (as in CI), which turns
//! the skip into a failure. It uses a fresh, uniquely named database in the
//! `apollo_test` namespace and removes that database afterwards, so it never
//! touches existing data.

// Test-only crate: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::time::SystemTime;

use apollo_config::{SqliteConfig, SurrealdbConfig};
use apollo_domain::{
    BlockedHash, BlocklistChange, Classification, Input, Item, ItemState, ModelOutput, ModelResult,
    ModelState, PerceptualHash, Prediction, Revocation, Sample, SystemTimeExt, Task, TaskError,
    TaskState, Url,
};
use apollo_storage::{
    ClaimMode, DeletedTask, Delivery, Fence, Held, Lease, ListVersion, PendingWebhook, Renewal,
    SqliteStorage, Storage, StorageError, SurrealStorage, TaskCursor, TaskQuery,
};
use std::time::Duration;

/// A finishing write's delivery for planted rows: pending, any receiver.
const OPEN: Delivery<'static> = Delivery::Open { target: None };

/// A finishing write's delivery claimed by `n1/p1`, for `t://x`.
const CLAIM: Delivery<'static> = Delivery::Claim {
    holder: "n1/p1",
    target: "t://x",
    ttl: Duration::from_secs(30),
};

/// Real task ids are hyphenated UUIDs; one test task uses that shape.
const UUID_ID: &str = "3f2a8c1e-9b4d-4e1a-8f00-0123456789ab";

fn sample_task(id: &str) -> Task {
    Task::new(
        id,
        vec![Item {
            input: Input::Image(Url {
                main: "http://x/a.jpg".into(),
                fallback: Some("http://y/a.jpg".into()),
            }),
            models: vec!["general".into(), "nsfw".into()],
            pipeline: Some("moderation".into()),
            state: ItemState::Queued,
            results: BTreeMap::new(),
            error: None,
            retries: 0,
            content_hash: None,
            stopped_by: None,
            pipeline_revision: None,
        }],
        Some(format!("owner-of-{id}")),
    )
}

fn query() -> TaskQuery {
    TaskQuery {
        owner: None,
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 50,
        after: None,
    }
}

/// The full persistence contract the engine relies on.
async fn exercise(store: &dyn Storage) {
    store.migrate().await.unwrap();
    store.migrate().await.unwrap(); // idempotent

    // --- create + reconstruct (metadata, idempotency key, timestamps)
    let mut t1 = sample_task("t1");
    t1.metadata.insert("record".into(), "42".into());
    t1.request_id = Some("req-1".into());
    store.create_task(&t1, None, None).await.unwrap();
    let t = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(t.state, TaskState::Queued);
    assert_eq!(t.metadata.get("record").map(String::as_str), Some("42"));
    assert_eq!(t.request_id.as_deref(), Some("req-1"));
    assert!(t.created_at > 0 && t.updated_at >= t.created_at);
    assert_eq!(t.finished_at, None);
    assert_eq!(t.items[0].pipeline.as_deref(), Some("moderation"));
    assert_eq!(t.items[0].results["general"].state, ModelState::Queued);
    assert_eq!(t.owner.as_deref(), Some("owner-of-t1"));
    assert!(store.get_task("missing").await.unwrap().is_none());
    // Ownerless tasks (submitted with auth disabled) round-trip as None.
    store
        .create_task(
            &Task {
                owner: None,
                ..sample_task("anon")
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(store.get_task("anon").await.unwrap().unwrap().owner, None);

    // --- idempotency key lookup is scoped to the owner
    assert_eq!(
        store
            .find_task_by_request(Some("owner-of-t1"), "req-1")
            .await
            .unwrap()
            .as_deref(),
        Some("t1")
    );
    assert!(
        store
            .find_task_by_request(Some("someone-else"), "req-1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .find_task_by_request(None, "req-1")
            .await
            .unwrap()
            .is_none()
    );
    let mut anon2 = sample_task("anon2");
    anon2.owner = None;
    anon2.request_id = Some("req-1".into());
    store.create_task(&anon2, None, None).await.unwrap();
    assert_eq!(
        store
            .find_task_by_request(None, "req-1")
            .await
            .unwrap()
            .as_deref(),
        Some("anon2")
    );

    // --- steps marker on a model with no result row yet: starts processing
    assert_eq!(store.steps_completed("t1", 0, "general").await.unwrap(), 0);
    store
        .set_steps_completed("t1", 0, "general", 5, Fence::Unchecked)
        .await
        .unwrap();
    assert_eq!(store.steps_completed("t1", 0, "general").await.unwrap(), 5);
    let t = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(t.items[0].results["general"].state, ModelState::Processing);

    // --- per-model results + frame checkpoints
    let hash = |at| PerceptualHash {
        hash: "ab".repeat(32),
        quality: 81,
        at,
    };
    let mut class = Classification::new(vec![Prediction::new(7, "seven", 0.99)]);
    class.hashes = vec![hash(0.0)];
    let out = ModelOutput::Classification(class);
    let mut done = ModelResult::done(out.clone());
    done.triggered_labels = vec![1, 7];
    done.low_quality = true;
    done.config_revision = Some(format!("cfg1:{}", "a".repeat(64)));
    store
        .upsert_model_result("t1", 0, "general", &done, Fence::Unchecked)
        .await
        .unwrap();
    let t = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(t.items[0].results["general"], done);
    // A later write of the result replaces what fired with its own.
    store
        .upsert_model_result(
            "t1",
            0,
            "general",
            &ModelResult::done(out.clone()),
            Fence::Unchecked,
        )
        .await
        .unwrap();
    let t = store.get_task("t1").await.unwrap().unwrap();
    assert!(t.items[0].results["general"].triggered_labels.is_empty());
    assert!(!t.items[0].results["general"].low_quality);
    assert_eq!(t.items[0].results["general"].config_revision, None);
    // A result write keeps the steps marker, and a marker write keeps the result.
    assert_eq!(store.steps_completed("t1", 0, "general").await.unwrap(), 5);
    store
        .set_steps_completed("t1", 0, "general", 6, Fence::Unchecked)
        .await
        .unwrap();
    assert_eq!(store.steps_completed("t1", 0, "general").await.unwrap(), 6);
    let t = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(t.items[0].results["general"].state, ModelState::Done);
    assert_eq!(t.items[0].results["general"].output, Some(out.clone()));
    store
        .upsert_model_result(
            "t1",
            0,
            "nsfw",
            &ModelResult::processing(),
            Fence::Unchecked,
        )
        .await
        .unwrap();
    let first: Vec<Sample> = (0..3u32)
        .map(|i| Sample::frame(i, i as f64, Classification::default()))
        .collect();
    assert!(
        store
            .append_samples("t1", 0, "nsfw", &first, Fence::Unchecked)
            .await
            .unwrap()
    );
    // A second batch: replaces sample 2, adds 3 and 4.
    let batch: Vec<Sample> = (2..5u32)
        .map(|i| {
            let mut class =
                Classification::new(vec![Prediction::new(i, format!("label {i}"), 0.1)]);
            class.hashes = vec![hash(i as f64 + 0.5)];
            Sample::frame(i, i as f64 + 0.5, class)
        })
        .collect();
    assert!(
        store
            .append_samples("t1", 0, "nsfw", &batch, Fence::Unchecked)
            .await
            .unwrap()
    );
    assert!(
        !store
            .append_samples("t1", 0, "nsfw", &[], Fence::Unchecked)
            .await
            .unwrap()
    );
    let samples = store.load_samples("t1", 0, "nsfw").await.unwrap();
    assert_eq!(
        samples.iter().map(|f| f.index).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4]
    );
    assert_eq!((samples[2].start, samples[2].end()), (2.5, 2.5));
    assert_eq!(samples[4].classification.predictions[0].label, 4);
    assert_eq!(samples[4].classification.predictions[0].name, "label 4");
    assert_eq!(samples[4].classification.hashes, [hash(4.5)]);
    assert!(samples[0].classification.hashes.is_empty());
    let t = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(t.items[0].results["general"].output, Some(out.clone()));
    assert_eq!(t.items[0].results["nsfw"].state, ModelState::Processing);

    // --- resume bookkeeping: attempts
    store
        .set_task_state("t1", TaskState::Processing, Fence::Unchecked)
        .await
        .unwrap();
    let incomplete = store.load_incomplete_tasks().await.unwrap();
    assert!(incomplete.iter().any(|t| t.id == "t1"));
    assert_eq!(store.increment_attempts("t1").await.unwrap(), 1);
    assert_eq!(store.increment_attempts("t1").await.unwrap(), 2);
    store
        .set_item_retries("t1", 0, 2, Fence::Unchecked)
        .await
        .unwrap();
    assert_eq!(
        store.get_task("t1").await.unwrap().unwrap().items[0].retries,
        2
    );
    assert_eq!(
        store.get_task("t1").await.unwrap().unwrap().items[0].content_hash,
        None
    );
    assert!(
        store
            .set_item_content_hash("t1", 0, "ab12", Fence::Unchecked)
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_task("t1").await.unwrap().unwrap().items[0]
            .content_hash
            .as_deref(),
        Some("ab12")
    );
    assert_eq!(
        store.get_task("t1").await.unwrap().unwrap().items[0].stopped_by,
        None
    );
    assert!(
        store
            .set_item_stopped_by("t1", 0, Some("nsfw"), Fence::Unchecked)
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_task("t1").await.unwrap().unwrap().items[0]
            .stopped_by
            .as_deref(),
        Some("nsfw")
    );
    assert_eq!(
        store.get_task("t1").await.unwrap().unwrap().items[0].pipeline_revision,
        None
    );
    for revision in ["pl1:one", "pl1:two"] {
        assert!(
            store
                .set_item_pipeline_revision("t1", 0, revision, Fence::Unchecked)
                .await
                .unwrap()
        );
        assert_eq!(
            store.get_task("t1").await.unwrap().unwrap().items[0]
                .pipeline_revision
                .as_deref(),
            Some(revision)
        );
    }

    // --- counts by state (t1 processing, anon + anon2 queued)
    let mut counts = store.count_tasks_by_state().await.unwrap();
    counts.sort_by_key(|(s, _)| s.as_str());
    assert_eq!(
        counts,
        vec![(TaskState::Processing, 1), (TaskState::Queued, 2)]
    );

    // --- conditional cancel: active -> cancelled; finished stays finished
    store
        .create_task(&sample_task(UUID_ID), None, None)
        .await
        .unwrap();
    assert!(store.cancel_task_if_active(UUID_ID).await.unwrap());
    let t2 = store.get_task(UUID_ID).await.unwrap().unwrap();
    assert_eq!(t2.state, TaskState::Cancelled);
    assert!(t2.finished_at.is_some(), "a cancelled task is finished");
    assert!(!store.cancel_task_if_active(UUID_ID).await.unwrap());
    store
        .set_task_state("t1", TaskState::Completed, Fence::Unchecked)
        .await
        .unwrap();
    assert!(!store.cancel_task_if_active("t1").await.unwrap());
    let done = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(done.state, TaskState::Completed);
    let finished = done.finished_at.expect("a completed task is finished");
    // The first finish wins: a later write, finishing it again, otherwise or
    // reopening it, changes nothing, and the first finish time stays. Times
    // are whole seconds, so wait past the next one for this to be able to fail.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    for state in [
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Processing,
    ] {
        assert!(
            !store
                .set_task_state("t1", state, Fence::Unchecked)
                .await
                .unwrap(),
            "{state:?} over a finished task"
        );
    }
    let kept = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(
        (kept.state, kept.finished_at),
        (TaskState::Completed, Some(finished))
    );
    assert!(!store.cancel_task_if_active("missing").await.unwrap());
    assert!(
        !store
            .set_task_state("missing", TaskState::Failed, Fence::Unchecked)
            .await
            .unwrap()
    );

    // A second task with a stored id is refused, and the first is kept.
    match store.create_task(&sample_task("t1"), None, None).await {
        Err(StorageError::TaskExists(id)) => assert_eq!(id, "t1"),
        other => panic!("a duplicate create: {other:?}"),
    }
    assert_eq!(store.get_task("t1").await.unwrap().unwrap(), kept);

    // --- webhook delivery flag
    store
        .set_item_state("t1", 0, ItemState::Completed, None, Fence::Unchecked, CLAIM)
        .await
        .unwrap();
    // Only t1's item is terminal; the others (anon, anon2, the UUID task) are
    // still queued and must not be listed.
    let pending = store.items_pending_webhook().await.unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|p| (p.task_id.as_str(), p.item_index))
            .collect::<Vec<_>>(),
        [("t1", 0)]
    );
    assert!(
        store
            .mark_webhook_delivered("t1", 0, "n1/p1")
            .await
            .unwrap()
    );
    let pending = store.items_pending_webhook().await.unwrap();
    assert!(!pending.iter().any(|p| p.task_id == "t1"));
    // A finished item keeps its state.
    for state in [ItemState::Processing, ItemState::Failed] {
        assert!(
            !store
                .set_item_state("t1", 0, state, None, Fence::Unchecked, OPEN)
                .await
                .unwrap(),
            "{state:?} over a finished item"
        );
    }
    assert_eq!(
        store.get_task("t1").await.unwrap().unwrap().items[0].state,
        ItemState::Completed
    );
    assert!(
        !store
            .set_item_state("t1", 7, ItemState::Failed, None, Fence::Unchecked, OPEN)
            .await
            .unwrap(),
        "no such item"
    );
    // Failed and cancelled items are pending too; queued and processing ones are
    // not. Compared as a set: the query has no defined order.
    // A kind other than the fallback's, so storing the message alone would fail.
    let err = TaskError::fetch("fetch failed");
    store
        .set_item_state(
            "anon",
            0,
            ItemState::Failed,
            Some(&err),
            Fence::Unchecked,
            OPEN,
        )
        .await
        .unwrap();
    store
        .set_item_state(
            "anon2",
            0,
            ItemState::Cancelled,
            None,
            Fence::Unchecked,
            OPEN,
        )
        .await
        .unwrap();
    store
        .set_item_state(
            UUID_ID,
            0,
            ItemState::Processing,
            None,
            Fence::Unchecked,
            OPEN,
        )
        .await
        .unwrap();
    let mut pending: Vec<(String, usize)> = store
        .items_pending_webhook()
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.task_id, p.item_index))
        .collect();
    pending.sort();
    assert_eq!(pending, vec![("anon".into(), 0), ("anon2".into(), 0)]);
    let anon = store.get_task("anon").await.unwrap().unwrap();
    assert_eq!(anon.items[0].error, Some(err));

    // --- result cache + purge
    store
        .cache_store("t", "h", "m", "main", &out, Fence::Unchecked)
        .await
        .unwrap();
    store
        .url_cache_store("t", "u", "m", "main", "h", Fence::Unchecked)
        .await
        .unwrap();
    assert_eq!(
        store.cache_lookup("h", "m", "main", 0).await.unwrap(),
        Some(out.clone())
    );
    assert_eq!(
        store
            .url_cache_lookup("u", "m", "main", 0)
            .await
            .unwrap()
            .as_deref(),
        Some("h")
    );
    assert!(
        store
            .cache_lookup("h", "m", "main", SystemTime::now().unix_secs() + 3600)
            .await
            .unwrap()
            .is_none(),
        "entries older than the freshness bound are ignored"
    );
    assert!(
        store
            .url_cache_lookup("u", "m", "main", SystemTime::now().unix_secs() + 3600)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .cache_lookup("h", "m", "other", 0)
            .await
            .unwrap()
            .is_none(),
        "another revision misses"
    );
    // Storing again replaces the entry.
    let newer =
        ModelOutput::Classification(Classification::new(vec![Prediction::new(8, "eight", 0.5)]));
    store
        .cache_store("t", "h", "m", "main", &newer, Fence::Unchecked)
        .await
        .unwrap();
    assert_eq!(
        store.cache_lookup("h", "m", "main", 0).await.unwrap(),
        Some(newer)
    );
    assert_eq!(
        store
            .purge_cache_before(SystemTime::now().unix_secs() - 3600)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .purge_cache_before(SystemTime::now().unix_secs() + 10)
            .await
            .unwrap(),
        2
    );
    assert!(
        store
            .cache_lookup("h", "m", "main", 0)
            .await
            .unwrap()
            .is_none()
    );

    // --- listing: newest first, paged, filtered, scoped to an owner
    for i in 1..=5 {
        let mut t = sample_task(&format!("p{i}"));
        t.owner = Some("lister".into());
        store.create_task(&t, None, None).await.unwrap();
    }
    store
        .set_task_state("p2", TaskState::Failed, Fence::Unchecked)
        .await
        .unwrap();
    let mine = TaskQuery {
        owner: Some(Some("lister".into())),
        limit: 2,
        ..query()
    };
    let mut seen = Vec::new();
    let mut page = store.list_tasks(&mine).await.unwrap();
    loop {
        assert!(page.tasks.len() <= 2);
        seen.extend(page.tasks.iter().map(|t| t.id.clone()));
        let Some(next) = page.next.take() else { break };
        page = store
            .list_tasks(&TaskQuery {
                after: Some(next),
                ..mine.clone()
            })
            .await
            .unwrap();
    }
    assert_eq!(
        seen,
        vec!["p5", "p4", "p3", "p2", "p1"],
        "newest first, no gaps"
    );
    let failed = store
        .list_tasks(&TaskQuery {
            states: vec![TaskState::Failed],
            ..mine.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        failed
            .tasks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        vec!["p2"]
    );
    assert!(failed.next.is_none());
    let anonymous = store
        .list_tasks(&TaskQuery {
            owner: Some(None),
            ..query()
        })
        .await
        .unwrap();
    let mut ids: Vec<&str> = anonymous.tasks.iter().map(|t| t.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, vec!["anon", "anon2"]);
    let everyone = store.list_tasks(&query()).await.unwrap();
    assert!(everyone.tasks.len() >= 9);
    assert!(
        store
            .list_tasks(&TaskQuery {
                created_after: Some(SystemTime::now().unix_secs() + 3600),
                ..query()
            })
            .await
            .unwrap()
            .tasks
            .is_empty()
    );

    // --- retention: finished tasks (and their children) are purged
    store
        .set_task_state("anon", TaskState::Completed, Fence::Unchecked)
        .await
        .unwrap();
    // t1, the UUID task, anon and p2 are finished.
    assert_eq!(
        store
            .purge_finished_before(SystemTime::now().unix_secs() + 10)
            .await
            .unwrap(),
        4
    );
    assert!(store.get_task("t1").await.unwrap().is_none());
    assert!(store.get_task(UUID_ID).await.unwrap().is_none());
    assert!(
        store
            .load_samples("t1", 0, "nsfw")
            .await
            .unwrap()
            .is_empty()
    );
    // No children were left behind: the id can be used again from scratch.
    store
        .create_task(&sample_task("t1"), None, None)
        .await
        .unwrap();
    let again = store.get_task("t1").await.unwrap().unwrap();
    assert_eq!(again.items.len(), 1);
    assert_eq!(again.items[0].results["general"].state, ModelState::Queued);
    assert_eq!(store.steps_completed("t1", 0, "general").await.unwrap(), 0);
    assert!(
        store.get_task("p1").await.unwrap().is_some(),
        "active tasks stay"
    );
    assert_eq!(
        store
            .purge_finished_before(SystemTime::now().unix_secs() + 10)
            .await
            .unwrap(),
        0
    );

    // --- failing an item: the item and the listed models, in one write
    store
        .create_task(&sample_task("f1"), None, None)
        .await
        .unwrap();
    let err = TaskError::fetch("unreachable");
    let general = ["general".to_string()];
    assert!(
        store
            .set_item_failed("f1", 0, &err, &general, Fence::Unchecked, OPEN)
            .await
            .unwrap()
    );
    let f1 = store.get_task("f1").await.unwrap().unwrap();
    assert_eq!(f1.items[0].state, ItemState::Failed);
    assert_eq!(f1.items[0].error.as_ref(), Some(&err));
    assert_eq!(f1.items[0].results["general"].state, ModelState::Failed);
    assert_eq!(f1.items[0].results["general"].error.as_ref(), Some(&err));
    assert_ne!(f1.items[0].results["nsfw"].state, ModelState::Failed);
    // Once finished, nothing more is written.
    let nsfw = ["nsfw".to_string()];
    assert!(
        !store
            .set_item_failed("f1", 0, &err, &nsfw, Fence::Unchecked, OPEN)
            .await
            .unwrap()
    );
    assert_eq!(store.get_task("f1").await.unwrap().unwrap(), f1);
    assert!(
        !store
            .set_item_failed("f1", 7, &err, &nsfw, Fence::Unchecked, OPEN)
            .await
            .unwrap()
    );

    // --- a retried item goes on, and finishes
    store
        .create_task(&sample_task("r1"), None, None)
        .await
        .unwrap();
    for state in [
        ItemState::Processing,
        ItemState::Retrying,
        ItemState::Processing,
        ItemState::Retrying,
        ItemState::Completed,
    ] {
        assert!(
            store
                .set_item_state("r1", 0, state, None, Fence::Unchecked, OPEN)
                .await
                .unwrap(),
            "{state:?}"
        );
    }

    // --- two writers storing one id at the same moment: one stores it, the
    // other is told it exists
    for round in 0..5 {
        let id = format!("dup{round}");
        let task = sample_task(&id);
        let (first, second) = tokio::join!(
            store.create_task(&task, None, None),
            store.create_task(&task, None, None)
        );
        let outcome = |r: Result<(), StorageError>| match r {
            Ok(()) => "stored",
            Err(StorageError::TaskExists(_)) => "exists",
            Err(e) => panic!("{id}: {e}"),
        };
        let mut outcomes = [outcome(first), outcome(second)];
        outcomes.sort();
        assert_eq!(outcomes, ["exists", "stored"], "{id}");
    }
}

/// Deleting a task: its data goes, with the cache entries made from its
/// content; a tombstone keeps its id, owner and request id (found by the
/// key, not listed unless asked for) until retention; no runner's write
/// lands after it.
async fn exercise_delete(store: &dyn Storage) {
    let token = "tok-d";
    let held = Held {
        task_id: "d1".into(),
        token: token.into(),
    };
    let mut t = sample_task("d1");
    t.owner = Some("deleter".into());
    t.request_id = Some("req-d".into());
    t.metadata.insert("record".into(), "7".into());
    t.items[0].input = Input::Bytes {
        path: "/uploads/d1.bin".into(),
        kind: apollo_domain::MediaKind::Image,
    };
    t.items[0].content_hash = Some("c1".into());
    store
        .create_task(
            &t,
            Some(&lease(token, "n1", Duration::from_secs(60))),
            Some("n1"),
        )
        .await
        .unwrap();
    let fence = Fence::Claim(token);
    let out =
        ModelOutput::Classification(Classification::new(vec![Prediction::new(1, "one", 0.9)]));
    assert!(
        store
            .upsert_model_result("d1", 0, "nsfw", &ModelResult::processing(), fence)
            .await
            .unwrap()
    );
    let frames: Vec<Sample> = (0..3u32)
        .map(|i| Sample::frame(i, i as f64, Classification::default()))
        .collect();
    assert!(
        store
            .append_samples("d1", 0, "nsfw", &frames, fence)
            .await
            .unwrap()
    );
    assert!(
        store
            .set_steps_completed("d1", 0, "nsfw", 2, fence)
            .await
            .unwrap()
    );
    assert!(
        store
            .set_item_state("d1", 0, ItemState::Completed, None, fence, OPEN)
            .await
            .unwrap()
    );
    assert!(has(&store.items_pending_webhook().await.unwrap(), "d1"));
    // Its content's cache entries, and another content's.
    for (content, url) in [("c1", "u1"), ("c2", "u2")] {
        assert!(
            store
                .cache_store("d1", content, "m", "main", &out, fence)
                .await
                .unwrap()
        );
        assert!(
            store
                .cache_store("d1", content, "m", "other", &out, fence)
                .await
                .unwrap()
        );
        assert!(
            store
                .url_cache_store("d1", url, "m", "main", content, fence)
                .await
                .unwrap()
        );
    }
    let before = store.get_task("d1").await.unwrap().unwrap();

    let deleted = store.delete_task("d1").await.unwrap().unwrap();
    assert_eq!(
        deleted,
        DeletedTask {
            deleted_now: true,
            uploads: vec!["/uploads/d1.bin".into()],
            cache_entries: 3,
        }
    );
    let tomb = store.get_task("d1").await.unwrap().unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    assert!(tomb.items.is_empty());
    assert!(tomb.metadata.is_empty());
    assert_eq!(tomb.owner.as_deref(), Some("deleter"));
    assert_eq!(tomb.request_id.as_deref(), Some("req-d"));
    assert_eq!(tomb.created_at, before.created_at);
    assert!(tomb.updated_at >= before.updated_at);
    assert_eq!(tomb.finished_at, None);
    // The key still finds it.
    assert_eq!(
        store
            .find_task_by_request(Some("deleter"), "req-d")
            .await
            .unwrap()
            .as_deref(),
        Some("d1")
    );
    // Its data is gone, with its pending webhook.
    assert!(
        store
            .load_samples("d1", 0, "nsfw")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.steps_completed("d1", 0, "nsfw").await.unwrap(), 0);
    assert!(!has(&store.items_pending_webhook().await.unwrap(), "d1"));
    // So are the cache entries of its content (every revision), and the URL
    // hints pointing at it; another content's stay.
    for rev in ["main", "other"] {
        assert!(
            store
                .cache_lookup("c1", "m", rev, 0)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .cache_lookup("c2", "m", rev, 0)
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(
        store
            .url_cache_lookup("u1", "m", "main", 0)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .url_cache_lookup("u2", "m", "main", 0)
            .await
            .unwrap()
            .as_deref(),
        Some("c2")
    );

    // The runner's claim is gone: none of its writes lands, and nothing
    // comes back.
    assert!(
        !store
            .append_samples("d1", 0, "nsfw", &frames, fence)
            .await
            .unwrap()
    );
    assert!(
        store
            .load_samples("d1", 0, "nsfw")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .set_steps_completed("d1", 0, "nsfw", 3, fence)
            .await
            .unwrap()
    );
    assert!(
        !store
            .upsert_model_result("d1", 0, "nsfw", &ModelResult::done(out.clone()), fence)
            .await
            .unwrap()
    );
    assert!(
        !store
            .set_item_state("d1", 0, ItemState::Failed, None, fence, OPEN)
            .await
            .unwrap()
    );
    assert!(
        !store
            .set_item_content_hash("d1", 0, "c3", fence)
            .await
            .unwrap()
    );
    // Its content isn't cached again either.
    assert!(
        !store
            .cache_store("d1", "c1", "m", "main", &out, fence)
            .await
            .unwrap()
    );
    assert!(
        !store
            .url_cache_store("d1", "u1", "m", "main", "c1", fence)
            .await
            .unwrap()
    );
    assert!(
        store
            .cache_lookup("c1", "m", "main", 0)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .url_cache_lookup("u1", "m", "main", 0)
            .await
            .unwrap()
            .is_none()
    );
    for state in [TaskState::Processing, TaskState::Completed] {
        assert!(!store.set_task_state("d1", state, fence).await.unwrap());
        assert!(
            !store
                .set_task_state("d1", state, Fence::Unchecked)
                .await
                .unwrap()
        );
    }
    assert!(!store.cancel_task_if_active("d1").await.unwrap());
    assert_eq!(
        store
            .renew_claims(std::slice::from_ref(&held), Duration::from_secs(60))
            .await
            .unwrap(),
        [Renewal::Lost]
    );
    assert_eq!(store.release_claims(&[held]).await.unwrap(), 0);
    // Never claimable again, in any mode.
    assert_eq!(
        claimable(store, "d1", "n1", Duration::ZERO).await,
        [None, None, None]
    );
    assert_eq!(
        store
            .claim_task(
                "d1",
                &lease("tok-e", "n1", Duration::from_secs(60)),
                ClaimMode::Force,
                Duration::ZERO
            )
            .await
            .unwrap(),
        None
    );
    assert!(
        !store
            .load_incomplete_tasks()
            .await
            .unwrap()
            .iter()
            .any(|t| t.id == "d1")
    );
    let after = store.get_task("d1").await.unwrap().unwrap();
    assert_eq!(after, tomb);

    // Idempotent: a tombstone is left as it is.
    assert_eq!(
        store.delete_task("d1").await.unwrap(),
        Some(DeletedTask::default())
    );
    assert_eq!(store.get_task("d1").await.unwrap().unwrap(), tomb);
    assert_eq!(store.delete_task("missing").await.unwrap(), None);

    // A task that never ran, with no content hash: deleted as well.
    let mut queued = sample_task("d2");
    queued.owner = Some("deleter".into());
    store.create_task(&queued, None, None).await.unwrap();
    let deleted = store.delete_task("d2").await.unwrap().unwrap();
    assert_eq!(
        deleted,
        DeletedTask {
            deleted_now: true,
            uploads: Vec::new(),
            cache_entries: 0,
        }
    );
    assert!(
        store
            .cache_lookup("c2", "m", "main", 0)
            .await
            .unwrap()
            .is_some()
    );

    // Listed only when asked for by name; counted.
    let mine = TaskQuery {
        owner: Some(Some("deleter".into())),
        ..query()
    };
    assert!(store.list_tasks(&mine).await.unwrap().tasks.is_empty());
    let listed = store
        .list_tasks(&TaskQuery {
            states: vec![TaskState::Deleted],
            ..mine.clone()
        })
        .await
        .unwrap();
    assert_eq!(
        listed
            .tasks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["d2", "d1"]
    );
    let counts = store.count_tasks_by_state().await.unwrap();
    assert!(counts.contains(&(TaskState::Deleted, 2)), "{counts:?}");

    // Retention forgets the tombstones like any finished task: then the key
    // is free again.
    store
        .purge_finished_before(SystemTime::now().unix_secs() - 3600)
        .await
        .unwrap();
    assert!(store.get_task("d1").await.unwrap().is_some());
    let purged = store
        .purge_finished_before(SystemTime::now().unix_secs() + 10)
        .await
        .unwrap();
    assert!(purged >= 2, "{purged}");
    assert!(store.get_task("d1").await.unwrap().is_none());
    assert!(store.get_task("d2").await.unwrap().is_none());
    assert!(
        store
            .find_task_by_request(Some("deleter"), "req-d")
            .await
            .unwrap()
            .is_none()
    );
}

/// Deletes racing a run that saves checkpoints as fast as it can (through
/// `other`): a save in progress as the task is deleted either lands before the
/// delete, which removes it, or is refused. Many saves fall in one second, so
/// what each writes must not depend on the second.
async fn exercise_deletes_racing_checkpoints(store: &dyn Storage, other: &dyn Storage) {
    for round in 0..30u32 {
        let (id, token) = (format!("race-{round}"), format!("tok-race-{round}"));
        let fence = Fence::Claim(&token);
        store
            .create_task(
                &sample_task(&id),
                Some(&lease(&token, "n1", Duration::from_secs(60))),
                None,
            )
            .await
            .unwrap();
        store
            .upsert_model_result(&id, 0, "nsfw", &ModelResult::processing(), fence)
            .await
            .unwrap();
        let scan = async {
            let mut written = 0u32;
            for i in 0u32.. {
                let frames: Vec<Sample> = (0..20)
                    .map(|k| Sample::frame(i * 20 + k, f64::from(i), Classification::default()))
                    .collect();
                match other.append_samples(&id, 0, "nsfw", &frames, fence).await {
                    Ok(true) => written += 1,
                    Ok(false) => break,
                    // It may lose to the delete; the next one is refused.
                    Err(_) => {}
                }
            }
            written
        };
        let delete = async {
            tokio::time::sleep(Duration::from_millis(30 + u64::from(round % 7))).await;
            store.delete_task(&id).await
        };
        let (written, deleted) = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(scan, delete)
        })
        .await
        .expect("the scan is stopped by the delete");
        assert!(written > 0, "round {round}: the scan was running");
        assert!(deleted.unwrap().unwrap().deleted_now);
        let left = store.load_samples(&id, 0, "nsfw").await.unwrap();
        assert!(left.is_empty(), "round {round}: {} frames left", left.len());
    }
}

/// A delete while the task's run keeps saving checkpoints (through `other`, a
/// connection of its own): it goes through, takes every frame, and no later
/// checkpoint is written.
async fn exercise_delete_of_a_running_scan(store: &dyn Storage, other: &dyn Storage) {
    let token = "tok-scan";
    let fence = Fence::Claim(token);
    store
        .create_task(
            &sample_task("scan"),
            Some(&lease(token, "n1", Duration::from_secs(60))),
            None,
        )
        .await
        .unwrap();
    store
        .upsert_model_result("scan", 0, "nsfw", &ModelResult::processing(), fence)
        .await
        .unwrap();
    let frame = |i: u32| Sample::frame(i, f64::from(i), Classification::default());
    for chunk in (0..6000).collect::<Vec<u32>>().chunks(1000) {
        let frames: Vec<Sample> = chunk.iter().copied().map(frame).collect();
        assert!(
            store
                .append_samples("scan", 0, "nsfw", &frames, fence)
                .await
                .unwrap()
        );
    }
    // A checkpoint every few milliseconds, until one isn't written.
    let scan = async {
        let mut written = 0u32;
        for i in 6000u32.. {
            match other
                .append_samples("scan", 0, "nsfw", &[frame(i)], fence)
                .await
            {
                Ok(true) => written += 1,
                Ok(false) => break,
                // A checkpoint may lose to a concurrent write; the next one
                // goes on.
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        written
    };
    let delete = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        store.delete_task("scan").await
    };
    let (written, deleted) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(scan, delete)
    })
    .await
    .expect("the scan is stopped by the delete");
    assert!(written > 0, "the scan was running");
    assert!(deleted.unwrap().unwrap().deleted_now);
    assert!(
        store
            .load_samples("scan", 0, "nsfw")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.get_task("scan").await.unwrap().unwrap().state,
        TaskState::Deleted
    );
}

/// A task read while it is deleted is the whole task or the tombstone, never
/// part of one.
async fn exercise_reads_during_a_delete(store: &dyn Storage, other: &dyn Storage) {
    let out =
        ModelOutput::Classification(Classification::new(vec![Prediction::new(1, "one", 0.9)]));
    for n in 0..40u64 {
        let id = format!("read-{n}");
        let mut t = sample_task(&id);
        t.state = TaskState::Completed;
        // Several items, so a read of it in pieces takes a while.
        t.items[0].state = ItemState::Completed;
        for label in t.items[0].models.clone() {
            t.items[0]
                .results
                .insert(label, ModelResult::done(out.clone()));
        }
        t.items = vec![t.items[0].clone(); 4];
        store.create_task(&t, None, None).await.unwrap();
        let whole = store.get_task(&id).await.unwrap().unwrap();
        assert_eq!(whole.items, t.items);
        let reads = async {
            loop {
                let read = other.get_task(&id).await.unwrap().unwrap();
                if read.state == TaskState::Deleted {
                    assert!(read.items.is_empty() && read.metadata.is_empty());
                    return;
                }
                assert_eq!(read, whole, "half a task");
            }
        };
        let delete = async {
            tokio::time::sleep(Duration::from_micros(500 * (n % 10))).await;
            store.delete_task(&id).await.unwrap().unwrap()
        };
        let ((), deleted) = tokio::join!(reads, delete);
        assert!(deleted.deleted_now);
    }
}

/// A lease for `token`, held by node `node`, for `ttl`.
fn lease<'a>(token: &'a str, node: &'a str, ttl: Duration) -> Lease<'a> {
    Lease {
        token,
        node,
        process: "p",
        ttl,
    }
}

/// How claimable `id` is for `node`, per mode: (Force, Open, Expired), each
/// `None` (not claimable) or `Some(abandoned pin)`.
async fn claimable(
    store: &dyn Storage, id: &str, node: &str, grace: Duration,
) -> [Option<Option<String>>; 3] {
    let mut out = [None, None, None];
    for (i, mode) in [ClaimMode::Force, ClaimMode::Open, ClaimMode::Expired]
        .into_iter()
        .enumerate()
    {
        let rows = store
            .claimable_tasks(mode, node, &[], grace, None, 100)
            .await
            .unwrap();
        out[i] = rows
            .into_iter()
            .find(|c| c.id == id)
            .map(|c| c.abandoned_pin);
    }
    out
}

/// The lease contract: claims on the database clock, fences, renewals,
/// releases, attempts, pins.
async fn exercise_leases(store: &dyn Storage) {
    const SHORT: Duration = Duration::from_millis(300);
    const PAST_SHORT: Duration = Duration::from_millis(450);
    const LONG: Duration = Duration::from_secs(60);
    let none = Duration::ZERO;
    let held = |id: &str, token: &str| Held {
        task_id: id.into(),
        token: token.into(),
    };

    // A claimed task: claimable by nobody while its lease lives, except by
    // force; its runner's writes need its token.
    store
        .create_task(&sample_task("L1"), Some(&lease("a1", "A", LONG)), None)
        .await
        .unwrap();
    assert_eq!(
        claimable(store, "L1", "B", none).await,
        [Some(None), None, None]
    );
    assert_eq!(
        store
            .claim_task("L1", &lease("b1", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap(),
        None,
        "a live lease isn't taken over"
    );
    assert!(
        !store
            .set_task_state("L1", TaskState::Processing, Fence::Claim("b1"))
            .await
            .unwrap(),
        "fenced out"
    );
    assert!(
        store
            .set_task_state("L1", TaskState::Processing, Fence::Claim("a1"))
            .await
            .unwrap()
    );
    let err = TaskError::fetch("x");
    let general = ["general".to_string()];
    let done = ModelResult::done(ModelOutput::Classification(Classification::default()));
    for fence in [Fence::Claim("b1"), Fence::Claim("a1")] {
        let ours = fence == Fence::Claim("a1");
        assert_eq!(
            store
                .set_item_state("L1", 0, ItemState::Processing, None, fence, OPEN)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .upsert_model_result("L1", 0, "general", &done, fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store.set_item_retries("L1", 0, 1, fence).await.unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .set_item_content_hash("L1", 0, "cd34", fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .set_item_stopped_by("L1", 0, Some("general"), fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .set_item_pipeline_revision("L1", 0, "pl1:x", fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
    }
    assert!(
        !store
            .set_item_failed("L1", 0, &err, &general, Fence::Claim("b1"), OPEN)
            .await
            .unwrap()
    );
    let l1 = store.get_task("L1").await.unwrap().unwrap();
    assert_eq!(l1.items[0].state, ItemState::Processing);
    assert_eq!(l1.items[0].results["general"].state, ModelState::Done);
    assert_eq!(l1.items[0].retries, 1);

    // Renewing: by id and token only, and not a change to the task. Times
    // are whole seconds: wait for the next one, so a touched `updated_at`
    // would show.
    let second = SystemTime::now().unix_secs();
    while SystemTime::now().unix_secs() == second {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        store
            .renew_claims(
                &[held("L1", "a1"), held("L1", "b1"), held("nope", "a1")],
                LONG
            )
            .await
            .unwrap(),
        [
            Renewal::Held(TaskState::Processing),
            Renewal::Lost,
            Renewal::Lost
        ]
    );
    let renewed = store.get_task("L1").await.unwrap().unwrap();
    assert_eq!(renewed.updated_at, l1.updated_at);
    assert_eq!(renewed, l1);

    // An expired lease: taken over, counting an attempt, and the old runner
    // is fenced out.
    store
        .create_task(&sample_task("L2"), Some(&lease("a2", "A", SHORT)), None)
        .await
        .unwrap();
    assert_eq!(
        claimable(store, "L2", "B", none).await,
        [Some(None), None, None]
    );
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L2", "B", none).await,
        [Some(None), None, Some(None)]
    );
    assert_eq!(
        store
            .claim_task("L2", &lease("b2", "B", LONG), ClaimMode::Open, none)
            .await
            .unwrap(),
        None,
        "an expired claim isn't open"
    );
    assert_eq!(
        store
            .claim_task("L2", &lease("b2", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap(),
        Some(1),
        "a takeover of a lapsed claim counts an attempt"
    );
    assert_eq!(
        store
            .renew_claims(&[held("L2", "a2"), held("L2", "b2")], LONG)
            .await
            .unwrap(),
        [Renewal::Lost, Renewal::Held(TaskState::Queued)]
    );
    assert!(
        !store
            .set_task_state("L2", TaskState::Failed, Fence::Claim("a2"))
            .await
            .unwrap()
    );

    // Released: open at once, and the next claim counts nothing.
    assert_eq!(
        store
            .release_claims(&[held("L2", "b2"), held("L2", "a2")])
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        claimable(store, "L2", "C", none).await,
        [Some(None), Some(None), Some(None)]
    );
    assert_eq!(
        store
            .claim_task("L2", &lease("c2", "C", LONG), ClaimMode::Open, none)
            .await
            .unwrap(),
        Some(1),
        "no attempt for a handed-back claim"
    );
    // Force takes even a live lease, and counts the claim it replaces.
    assert_eq!(
        store
            .claim_task("L2", &lease("d2", "D", LONG), ClaimMode::Force, none)
            .await
            .unwrap(),
        Some(2)
    );

    // Never claimed (stored before leases): open, and no attempt.
    store
        .create_task(&sample_task("L3"), None, None)
        .await
        .unwrap();
    assert_eq!(
        claimable(store, "L3", "B", none).await,
        [Some(None), Some(None), Some(None)]
    );
    assert_eq!(
        store
            .claim_task("L3", &lease("b3", "B", LONG), ClaimMode::Open, none)
            .await
            .unwrap(),
        Some(0)
    );

    // Pinned to node A: others leave it until A's lease ended more than the
    // grace ago, then may only fail it; A itself may run it.
    store
        .create_task(
            &sample_task("L4"),
            Some(&lease("a4", "A", SHORT)),
            Some("A"),
        )
        .await
        .unwrap();
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L4", "B", LONG).await,
        [Some(Some("A".into())), None, None],
        "within the grace"
    );
    assert_eq!(
        claimable(store, "L4", "A", LONG).await,
        [Some(None), None, Some(None)],
        "its own node"
    );
    assert_eq!(
        store
            .claim_task("L4", &lease("b4", "B", LONG), ClaimMode::Expired, LONG)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        claimable(store, "L4", "B", none).await,
        [Some(Some("A".into())), None, Some(Some("A".into()))],
        "past the grace"
    );
    let row = |rows: Vec<apollo_storage::Claimable>, id: &str| {
        rows.into_iter().find(|c| c.id == id).expect("listed")
    };
    let own = row(
        store
            .claimable_tasks(ClaimMode::Force, "A", &[], LONG, None, 100)
            .await
            .unwrap(),
        "L4",
    );
    assert_eq!(
        (own.pinned_here, own.stale),
        (true, false),
        "its own, within the grace"
    );
    let other = row(
        store
            .claimable_tasks(ClaimMode::Force, "B", &[], none, None, 100)
            .await
            .unwrap(),
        "L4",
    );
    assert_eq!(
        (other.pinned_here, other.stale),
        (false, true),
        "another's, past the grace"
    );
    assert!(
        store
            .claim_task("L4", &lease("b4", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap()
            .is_some()
    );

    // Pinned and cancelled: finishing it reads no input, so the pin doesn't
    // hold it back, and it isn't reported abandoned.
    store
        .create_task(
            &sample_task("L7"),
            Some(&lease("a7", "A", SHORT)),
            Some("A"),
        )
        .await
        .unwrap();
    assert!(store.cancel_task_if_active("L7").await.unwrap());
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L7", "B", LONG).await,
        [Some(None), None, Some(None)]
    );
    assert!(
        store
            .claim_task("L7", &lease("b7", "B", LONG), ClaimMode::Expired, LONG)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .set_item_state(
                "L7",
                0,
                ItemState::Cancelled,
                None,
                Fence::Claim("b7"),
                OPEN
            )
            .await
            .unwrap()
    );

    // Stored before leases: stale (nobody has held it since).
    store
        .create_task(&sample_task("L8"), None, None)
        .await
        .unwrap();
    let legacy = row(
        store
            .claimable_tasks(ClaimMode::Force, "B", &[], LONG, None, 100)
            .await
            .unwrap(),
        "L8",
    );
    assert_eq!((legacy.pinned_here, legacy.stale), (false, true));

    // A cancelled task is claimable while it has unfinished items (to finish
    // them), and not once they are.
    store
        .create_task(&sample_task("L5"), Some(&lease("a5", "A", SHORT)), None)
        .await
        .unwrap();
    assert!(store.cancel_task_if_active("L5").await.unwrap());
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L5", "B", none).await,
        [Some(None), None, Some(None)]
    );
    let rows = store
        .claimable_tasks(ClaimMode::Expired, "B", &[], none, None, 100)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().find(|c| c.id == "L5").map(|c| c.state),
        Some(TaskState::Cancelled)
    );
    assert!(
        store
            .set_item_state(
                "L5",
                0,
                ItemState::Cancelled,
                None,
                Fence::Claim("a5"),
                OPEN
            )
            .await
            .unwrap()
    );
    assert_eq!(claimable(store, "L5", "B", none).await, [None, None, None]);
    assert_eq!(
        store
            .claim_task("L5", &lease("b5", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap(),
        None
    );

    // Skipped ids, oldest first, and paging.
    let all = store
        .claimable_tasks(ClaimMode::Force, "B", &[], none, None, 100)
        .await
        .unwrap();
    let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.windows(2).all(|w| {
        let (a, b) = (
            &all[ids.iter().position(|x| x == &w[0]).unwrap()],
            &all[ids.iter().position(|x| x == &w[1]).unwrap()],
        );
        (a.created_at, &a.id) < (b.created_at, &b.id)
    }));
    let skipped = store
        .claimable_tasks(ClaimMode::Force, "B", &["L1".to_string()], none, None, 100)
        .await
        .unwrap();
    assert!(!skipped.iter().any(|c| c.id == "L1"));
    assert_eq!(skipped.len() + 1, all.len());
    let first = store
        .claimable_tasks(ClaimMode::Force, "B", &[], none, None, 1)
        .await
        .unwrap();
    let cursor = TaskCursor {
        created_at: first[0].created_at,
        id: first[0].id.clone(),
    };
    let rest = store
        .claimable_tasks(ClaimMode::Force, "B", &[], none, Some(&cursor), 100)
        .await
        .unwrap();
    assert_eq!(
        std::iter::once(first[0].id.clone())
            .chain(rest.iter().map(|c| c.id.clone()))
            .collect::<Vec<_>>(),
        all.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
    );

    // Racing claimers: exactly one wins.
    store
        .create_task(&sample_task("L6"), Some(&lease("a6", "A", SHORT)), None)
        .await
        .unwrap();
    tokio::time::sleep(PAST_SHORT).await;
    let tokens: Vec<String> = (0..6).map(|i| format!("r{i}")).collect();
    let claims = futures_lite_join(store, &tokens).await;
    assert_eq!(
        claims.iter().filter(|c| c.is_some()).count(),
        1,
        "{claims:?}"
    );
}

/// What fired on a result, the config revision it was given under, and
/// whose gate stopped a pipeline, through creation, updates and failure.
async fn exercise_results(store: &dyn Storage) {
    // Results a task is created with keep what fired, and their revision.
    let mut r1 = sample_task("R1");
    let mut fired = ModelResult::done(ModelOutput::Classification(Classification::default()));
    fired.triggered_labels = vec![2, 9];
    fired.low_quality = true;
    fired.config_revision = Some(format!("cfg1:{}", "b".repeat(64)));
    r1.items[0].results.insert("general".into(), fired.clone());
    store.create_task(&r1, None, None).await.unwrap();
    let got = store.get_task("R1").await.unwrap().unwrap();
    assert_eq!(got.items[0].results["general"], fired);
    assert_eq!(got.items[0].results["nsfw"], ModelResult::queued());
    assert_eq!(got.items[0].stopped_by, None);
    assert_eq!(got.items[0].content_hash, None);

    // An item that arrives with its content hash (an upload hashed while it
    // was staged) has it stored with the task.
    let mut hashed = sample_task("R-hashed");
    hashed.items[0].content_hash = Some("cd56".into());
    store.create_task(&hashed, None, None).await.unwrap();
    assert_eq!(
        store.get_task("R-hashed").await.unwrap().unwrap().items[0]
            .content_hash
            .as_deref(),
        Some("cd56")
    );

    // Failing the item keeps the results it leaves alone; a model failed
    // with it has nothing fired, whatever an earlier write of it said.
    let mut half = ModelResult::done(ModelOutput::Classification(Classification::default()));
    half.triggered_labels = vec![4];
    half.config_revision = Some("cfg1:half".into());
    store
        .upsert_model_result("R1", 0, "nsfw", &half, Fence::Unchecked)
        .await
        .unwrap();
    store
        .set_item_stopped_by("R1", 0, Some("general"), Fence::Unchecked)
        .await
        .unwrap();
    let err = TaskError::custom("boom");
    assert!(
        store
            .set_item_failed("R1", 0, &err, &["nsfw".to_string()], Fence::Unchecked, OPEN)
            .await
            .unwrap()
    );
    let got = store.get_task("R1").await.unwrap().unwrap();
    assert_eq!(got.items[0].results["general"], fired);
    let failed = &got.items[0].results["nsfw"];
    assert_eq!(failed.state, ModelState::Failed);
    assert!(failed.triggered_labels.is_empty() && !failed.low_quality);
    assert_eq!(failed.config_revision, None);
    assert_eq!(got.items[0].stopped_by.as_deref(), Some("general"));

    // A failed result keeps the revision its run recorded.
    let mut own = ModelResult::failed(TaskError::custom("model errored"));
    own.config_revision = Some("cfg1:own".into());
    store
        .upsert_model_result("R1", 0, "general", &own, Fence::Unchecked)
        .await
        .unwrap();
    let got = store.get_task("R1").await.unwrap().unwrap();
    assert_eq!(got.items[0].results["general"], own);

    // A name stored can be cleared again.
    assert!(
        store
            .set_item_stopped_by("R1", 0, None, Fence::Unchecked)
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_task("R1").await.unwrap().unwrap().items[0].stopped_by,
        None
    );
}

/// Whether `items` has `task_id`'s item 0.
fn has(items: &[PendingWebhook], task_id: &str) -> bool {
    items
        .iter()
        .any(|p| p.task_id == task_id && p.item_index == 0)
}

/// Finished-webhook delivery claims.
async fn exercise_webhook_claims(store: &dyn Storage) {
    let ttl = Duration::from_secs(30);
    // Settle what the other exercises left pending (a Force claim takes any).
    for p in store
        .claim_pending_webhooks("sweep", None, ClaimMode::Force, ttl, 1000)
        .await
        .unwrap()
    {
        assert!(
            store
                .mark_webhook_delivered(&p.task_id, p.item_index, "sweep")
                .await
                .unwrap()
        );
    }
    assert!(store.items_pending_webhook().await.unwrap().is_empty());

    let finish = |id: &'static str, delivery: Delivery<'static>| async move {
        store
            .create_task(&sample_task(id), None, None)
            .await
            .unwrap();
        assert!(
            store
                .set_item_state(
                    id,
                    0,
                    ItemState::Completed,
                    None,
                    Fence::Unchecked,
                    delivery
                )
                .await
                .unwrap()
        );
    };

    // (1) A finishing write's claim: listed as pending, but others take it
    // only by force.
    finish("W1", CLAIM).await;
    assert!(has(&store.items_pending_webhook().await.unwrap(), "W1"));
    for mode in [ClaimMode::Open, ClaimMode::Expired] {
        let got = store
            .claim_pending_webhooks("n2/p2", Some("t://x"), mode, ttl, 1000)
            .await
            .unwrap();
        assert!(!has(&got, "W1"), "{mode:?} took a live claim");
    }
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Force, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W1"));

    // (2) A lapsed claim: Expired takes it, Open doesn't.
    let short = Delivery::Claim {
        holder: "n1/p1",
        target: "t://x",
        ttl: Duration::from_millis(50),
    };
    finish("W2", short).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W2"), "Open took a lapsed claim");
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W2"), "Expired left a lapsed claim");

    // (3) Only for its receiver, or for any; a row for any receiver goes to
    // every one.
    finish("W3", short).await;
    finish("W3b", OPEN).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://y"), ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W3"), "another receiver's event");
    assert!(has(&got, "W3b"), "an event for any receiver");
    let got = store
        .claim_pending_webhooks("n2/p2", None, ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W3"), "a claim for any receiver");

    // (4) Only the holder marks it delivered.
    finish("W4", CLAIM).await;
    assert!(
        !store
            .mark_webhook_delivered("W4", 0, "n2/p2")
            .await
            .unwrap()
    );
    assert!(has(&store.items_pending_webhook().await.unwrap(), "W4"));
    assert!(
        store
            .mark_webhook_delivered("W4", 0, "n1/p1")
            .await
            .unwrap()
    );
    assert!(!has(&store.items_pending_webhook().await.unwrap(), "W4"));
    assert!(
        !store
            .mark_webhook_delivered("W4", 0, "n1/p1")
            .await
            .unwrap(),
        "marked twice"
    );

    // (5) A claim handed back is anyone's.
    finish("W5", CLAIM).await;
    assert!(!store.release_webhook_claim("W5", 0, "n2/p2").await.unwrap());
    assert!(store.release_webhook_claim("W5", 0, "n1/p1").await.unwrap());
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W5"), "a handed-back claim");

    // (6) Renewing says whether the claim is still held.
    finish("W6", CLAIM).await;
    let w6 = [PendingWebhook {
        task_id: "W6".into(),
        item_index: 0,
    }];
    assert_eq!(
        store.renew_webhook_claims("n1/p1", &w6, ttl).await.unwrap(),
        [true]
    );
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Force, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W6"));
    assert_eq!(
        store.renew_webhook_claims("n1/p1", &w6, ttl).await.unwrap(),
        [false]
    );
    assert_eq!(
        store.renew_webhook_claims("n2/p2", &w6, ttl).await.unwrap(),
        [true]
    );

    // (7) Webhooks off: nothing is kept to send.
    finish("W7", Delivery::Off).await;
    assert!(!has(&store.items_pending_webhook().await.unwrap(), "W7"));
    let got = store
        .claim_pending_webhooks("n2/p2", None, ClaimMode::Force, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W7"));

    // (8) A write that doesn't finish the item lists nothing pending, and the
    // finishing write's delivery is what counts.
    store
        .create_task(&sample_task("W8"), None, None)
        .await
        .unwrap();
    assert!(
        store
            .set_item_state(
                "W8",
                0,
                ItemState::Processing,
                None,
                Fence::Unchecked,
                CLAIM
            )
            .await
            .unwrap()
    );
    assert!(!has(&store.items_pending_webhook().await.unwrap(), "W8"));
    assert!(
        store
            .set_item_state(
                "W8",
                0,
                ItemState::Failed,
                None,
                Fence::Unchecked,
                Delivery::Open {
                    target: Some("t://x")
                }
            )
            .await
            .unwrap()
    );
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(
        has(&got, "W8"),
        "unclaimed: the earlier write claimed nothing"
    );

    // set_item_failed records it too.
    store
        .create_task(&sample_task("W8b"), None, None)
        .await
        .unwrap();
    let err = TaskError::fetch("fetch failed");
    assert!(
        store
            .set_item_failed("W8b", 0, &err, &[], Fence::Unchecked, CLAIM)
            .await
            .unwrap()
    );
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W8b"), "a failed item's live claim");
    assert!(
        store
            .mark_webhook_delivered("W8b", 0, "n1/p1")
            .await
            .unwrap()
    );

    // (10) At most `limit` at a time.
    finish("W10a", OPEN).await;
    finish("W10b", OPEN).await;
    let got = store
        .claim_pending_webhooks("n3/p3", None, ClaimMode::Open, ttl, 1)
        .await
        .unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
    let more = store
        .claim_pending_webhooks("n3/p3", None, ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(
        has(&more, "W10a") != has(&got, "W10a"),
        "the other one, next"
    );

    // (9) Concurrent claimers: at most one gets it (a conflict is not a claim).
    finish("W9", OPEN).await;
    let (x, y, z) = tokio::join!(
        store.claim_pending_webhooks("c1", None, ClaimMode::Open, ttl, 1000),
        store.claim_pending_webhooks("c2", None, ClaimMode::Open, ttl, 1000),
        store.claim_pending_webhooks("c3", None, ClaimMode::Open, ttl, 1000),
    );
    let winners = [x, y, z]
        .into_iter()
        .filter(|r| r.as_ref().is_ok_and(|got| has(got, "W9")))
        .count();
    assert!(winners <= 1, "{winners} claimers got W9");
}

/// The shared public key and token revocations.
async fn exercise_auth(store: &dyn Storage) {
    assert_eq!(store.auth_key().await.unwrap(), None, "a fresh database");
    // Instances starting together on a new database: one key wins, and every
    // one of them is told the same.
    let keys: Vec<String> = (0..8).map(|i| format!("k4.public.key{i}")).collect();
    let (a, b, c, d) = tokio::join!(
        store.publish_auth_key(&keys[0], "n0"),
        store.publish_auth_key(&keys[1], "n1"),
        store.publish_auth_key(&keys[2], "n2"),
        store.publish_auth_key(&keys[3], "n3"),
    );
    let (e, f, g, h) = tokio::join!(
        store.publish_auth_key(&keys[4], "n4"),
        store.publish_auth_key(&keys[5], "n5"),
        store.publish_auth_key(&keys[6], "n6"),
        store.publish_auth_key(&keys[7], "n7"),
    );
    let told: Vec<_> = [a, b, c, d, e, f, g, h]
        .into_iter()
        .map(|r| r.unwrap())
        .collect();
    let stored = store.auth_key().await.unwrap().unwrap();
    assert!(told.iter().all(|k| *k == stored), "{told:?} vs {stored:?}");
    assert!(keys.contains(&stored.public_key));
    let i = keys.iter().position(|k| *k == stored.public_key).unwrap();
    assert_eq!(stored.node.as_deref(), Some(format!("n{i}").as_str()));

    // Publishing again never replaces it; replacing does.
    let other = store
        .publish_auth_key("k4.public.other", "x")
        .await
        .unwrap();
    assert_eq!(other, stored);
    store
        .replace_auth_key("k4.public.rotated", "r")
        .await
        .unwrap();
    assert_eq!(
        store.auth_key().await.unwrap(),
        Some(apollo_storage::SharedKey {
            public_key: "k4.public.rotated".into(),
            node: Some("r".into()),
        })
    );

    // Revocations: once each, however often revoked.
    assert!(store.revocations().await.unwrap().is_empty());
    let id = Revocation::Id("jti-1".into());
    let subject = Revocation::Subject("bob".into());
    for _ in 0..2 {
        store.add_revocation(&id).await.unwrap();
        store.add_revocation(&subject).await.unwrap();
    }
    let mut listed = store.revocations().await.unwrap();
    listed.sort_by_key(std::string::ToString::to_string);
    assert_eq!(listed, [id.clone(), subject.clone()]);
    // An id and a subject with the same value are two entries.
    store
        .add_revocation(&Revocation::Subject("jti-1".into()))
        .await
        .unwrap();
    assert_eq!(store.revocations().await.unwrap().len(), 3);
    assert!(store.remove_revocation(&id).await.unwrap());
    assert!(!store.remove_revocation(&id).await.unwrap());
    let left = store.revocations().await.unwrap();
    assert_eq!(left.len(), 2);
    assert!(!left.contains(&id));
}

/// A PDQ hash of 64 `c`s.
fn pdq(c: char) -> String {
    c.to_string().repeat(64)
}

fn blocked(c: char, category: u32, reference: Option<&str>) -> BlockedHash {
    BlockedHash {
        hash: pdq(c),
        category,
        reference: reference.map(str::to_string),
    }
}

/// Every change of `list` after `after`, read `page` at a time.
async fn all_changes(
    store: &dyn Storage, list: &str, after: (u64, &str), page: usize,
) -> Vec<BlocklistChange> {
    let mut out: Vec<BlocklistChange> = Vec::new();
    let mut cursor = (after.0, after.1.to_string());
    loop {
        let rows = store
            .blocklist_changes(list, (cursor.0, &cursor.1), page)
            .await
            .unwrap();
        let Some(last) = rows.last() else {
            return out;
        };
        assert!(rows.len() <= page);
        cursor = (last.version, last.entry.hash.clone());
        out.extend(rows);
    }
}

/// Every active entry of `list`, read `page` at a time.
async fn all_entries(store: &dyn Storage, list: &str, page: usize) -> Vec<BlockedHash> {
    let mut out: Vec<BlockedHash> = Vec::new();
    loop {
        let after = out.last().map(|e| e.hash.clone());
        let rows = store
            .blocklist_page(list, after.as_deref(), page)
            .await
            .unwrap();
        if rows.is_empty() {
            return out;
        }
        assert!(rows.len() <= page);
        out.extend(rows);
    }
}

/// Shared PDQ blocklists. `other` is a second connection to the same
/// database.
async fn exercise_blocklist(store: &dyn Storage, other: &dyn Storage) {
    // A list that was never created is missing, not empty, and can't be
    // written to.
    assert_eq!(store.blocklist_header("bl").await.unwrap(), None);
    let refused = store
        .blocklist_apply("bl", &[blocked('a', 1, None)], &[], "admin")
        .await;
    assert!(
        matches!(refused, Err(StorageError::NoSuchList(ref l)) if l == "bl"),
        "{refused:?}"
    );
    assert_eq!(store.blocklist_header("bl").await.unwrap(), None);
    assert!(
        store
            .blocklist_page("bl", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(all_changes(store, "bl", (0, ""), 10).await.is_empty());
    assert_eq!(store.blocklist_get("bl", &pdq('a')).await.unwrap(), None);

    // Creating: version 0, no entries; again (from anywhere) is the same list.
    let created = store.blocklist_create("bl").await.unwrap();
    assert_eq!(
        (created.version, created.count, created.purged_version),
        (0, 0, 0)
    );
    assert!(!created.epoch.is_empty());
    assert_eq!(other.blocklist_create("bl").await.unwrap(), created);
    assert_eq!(
        store.blocklist_header("bl").await.unwrap(),
        Some(created.clone())
    );
    let second = store.blocklist_create("bl2").await.unwrap();
    assert_ne!(second.epoch, created.epoch, "each list gets its own epoch");
    // Two creates of one list at once (from two connections) agree on it.
    let (x, y) = tokio::join!(store.blocklist_create("bl3"), other.blocklist_create("bl3"));
    let x = x.unwrap();
    assert_eq!(y.unwrap(), x);
    assert_eq!(
        store.blocklist_header("bl3").await.unwrap(),
        Some(x.clone())
    );
    assert_ne!(x.epoch, created.epoch);

    let apply = |adds: Vec<BlockedHash>, removes: Vec<String>| async move {
        store
            .blocklist_apply("bl", &adds, &removes, "admin")
            .await
            .unwrap()
    };
    let header = || async { store.blocklist_header("bl").await.unwrap().unwrap() };
    // Every write answers with the epoch of the list it went to.
    let changed = |version, changed| ListVersion {
        version,
        epoch: created.epoch.clone(),
        changed,
    };

    // Adding.
    let a = blocked('a', 1, None);
    let b = blocked('b', 2, Some("case-1"));
    assert_eq!(
        apply(vec![a.clone(), b.clone()], vec![]).await,
        changed(1, 2)
    );
    let h = header().await;
    assert_eq!(
        (h.version, h.count, h.epoch.as_str()),
        (1, 2, created.epoch.as_str())
    );

    // A write where every entry already is as asked changes nothing, not
    // even the version: adding what's there, removing what isn't.
    assert_eq!(
        apply(vec![a.clone(), b.clone()], vec![]).await,
        changed(1, 0)
    );
    assert_eq!(apply(vec![], vec![pdq('c')]).await, changed(1, 0));
    assert_eq!((header().await.version, header().await.count), (1, 2));

    // Changing a category (or reference) is a change; the count stays.
    let b3 = blocked('b', 3, Some("case-1"));
    assert_eq!(apply(vec![b3.clone()], vec![]).await, changed(2, 1));
    let b3r = blocked('b', 3, Some("case-2"));
    assert_eq!(apply(vec![b3r.clone()], vec![]).await, changed(3, 1));
    assert_eq!(header().await.count, 2);

    // Removing, again (a no-op), and adding back: the count follows the
    // entries that flipped.
    assert_eq!(apply(vec![], vec![pdq('b')]).await, changed(4, 1));
    assert_eq!(header().await.count, 1);
    assert_eq!(apply(vec![], vec![pdq('b')]).await, changed(4, 0));
    assert_eq!(all_entries(store, "bl", 10).await, std::slice::from_ref(&a));
    assert_eq!(apply(vec![b3r.clone()], vec![]).await, changed(5, 1));
    assert_eq!(header().await.count, 2);
    // An add and a remove in one write, under one version.
    let c = blocked('c', 1, None);
    assert_eq!(apply(vec![c.clone()], vec![pdq('a')]).await, changed(6, 2));
    assert_eq!(header().await.count, 2);
    assert_eq!(all_entries(store, "bl", 10).await, [b3r.clone(), c.clone()]);

    // One entry by its hash, in any case: an active one of this list only,
    // with its category and reference.
    let get = |list: &'static str, hash: String| async move {
        store.blocklist_get(list, &hash).await.unwrap()
    };
    assert_eq!(get("bl", pdq('b')).await, Some(b3r.clone()));
    assert_eq!(get("bl", pdq('c').to_uppercase()).await, Some(c.clone()));
    assert_eq!(get("bl", pdq('a')).await, None, "removed");
    assert_eq!(get("bl", pdq('d')).await, None, "never added");
    assert_eq!(get("bl2", pdq('b')).await, None, "another list's");
    assert_eq!(get("nope", pdq('b')).await, None, "no such list");
    assert_eq!(get("bl", "abc".into()).await, None, "not a hash");
    assert_eq!(
        other.blocklist_get("bl", &pdq('b')).await.unwrap(),
        Some(b3r.clone())
    );

    // Hashes are keys whatever their case: uppercase finds the lowercase
    // entry.
    let upper = BlockedHash {
        hash: pdq('c').to_uppercase(),
        ..c.clone()
    };
    assert_eq!(apply(vec![upper], vec![]).await, changed(6, 0));
    assert_eq!(
        apply(vec![], vec![pdq('b').to_uppercase()]).await,
        changed(7, 1)
    );
    assert_eq!(all_entries(store, "bl", 10).await, std::slice::from_ref(&c));
    let e = BlockedHash {
        hash: pdq('e').to_uppercase(),
        ..blocked('e', 1, None)
    };
    assert_eq!(apply(vec![e], vec![]).await, changed(8, 1));
    assert_eq!(
        all_entries(store, "bl", 10).await,
        [c.clone(), blocked('e', 1, None)],
        "stored lowercase"
    );

    // A hash listed twice (in any case), or not a hash, is refused, and
    // nothing is written.
    // The error names the entry by its place, never by its hash.
    for (adds, removes, at) in [
        (
            vec![blocked('d', 1, None)],
            vec![pdq('d').to_uppercase()],
            "removes[0]",
        ),
        (
            vec![blocked('d', 1, None), blocked('d', 2, None)],
            vec![],
            "adds[1]",
        ),
        (
            vec![blocked('d', 1, None)],
            vec!["abc".to_string()],
            "removes[0]",
        ),
        (vec![blocked('g', 1, None)], vec![], "adds[0]"),
    ] {
        let refused = store.blocklist_apply("bl", &adds, &removes, "admin").await;
        let Err(StorageError::Invalid(why)) = refused else {
            panic!("{refused:?}");
        };
        assert!(why.starts_with(at), "{why}");
        assert!(!why.contains(&pdq('d')) && !why.contains("abc"), "{why}");
    }
    assert_eq!(header().await.version, 8);

    // Changes, removals included, in (version, hash) order, read across a
    // version that wrote several entries (not in hash order), a page at a
    // time.
    assert_eq!(
        apply(
            vec![
                blocked('3', 1, None),
                blocked('1', 1, None),
                blocked('2', 1, None)
            ],
            vec![]
        )
        .await,
        changed(9, 3)
    );
    assert_eq!(
        apply(vec![blocked('0', 2, None)], vec![]).await,
        changed(10, 1)
    );
    let all = all_changes(store, "bl", (0, ""), 100).await;
    let seen: Vec<(u64, String, bool)> = all
        .iter()
        .map(|c| (c.version, c.entry.hash.clone(), c.removed))
        .collect();
    assert_eq!(
        seen,
        [
            (6, pdq('a'), true),
            (6, pdq('c'), false),
            (7, pdq('b'), true),
            (8, pdq('e'), false),
            (9, pdq('1'), false),
            (9, pdq('2'), false),
            (9, pdq('3'), false),
            (10, pdq('0'), false),
        ]
    );
    assert_eq!(all[1].entry, c, "a change carries the entry");
    assert_eq!(all[2].entry.category, 3, "a tombstone keeps its category");
    assert_eq!(all[2].entry.reference, None, "but not its reference");
    for page in [1, 2, 3] {
        assert_eq!(all_changes(store, "bl", (0, ""), page).await, all);
    }
    // From inside version 9: the rest of it, then what came after.
    let rest = all_changes(store, "bl", (9, &pdq('1')), 1).await;
    assert_eq!(rest, all[5..]);
    // A cursor's hash in any case; past the end, even past any version that
    // can be stored; any limit.
    assert_eq!(
        all_changes(store, "bl", (9, &pdq('1').to_uppercase()), 2).await,
        all[5..]
    );
    assert!(
        all_changes(store, "bl", (10, &pdq('0')), 5)
            .await
            .is_empty()
    );
    for v in [11, i64::MAX as u64, u64::MAX] {
        assert!(all_changes(store, "bl", (v, ""), 5).await.is_empty());
    }
    assert_eq!(
        store
            .blocklist_changes("bl", (0, ""), usize::MAX)
            .await
            .unwrap(),
        all
    );
    // Pages of active entries, in hash order.
    let entries = all_entries(store, "bl", 2).await;
    let hashes: Vec<&str> = entries.iter().map(|e| e.hash.as_str()).collect();
    assert_eq!(
        hashes,
        [pdq('0'), pdq('1'), pdq('2'), pdq('3'), pdq('c'), pdq('e')]
    );
    assert_eq!(
        store
            .blocklist_page("bl", Some(&pdq('2')), 2)
            .await
            .unwrap(),
        [blocked('3', 1, None), c.clone()]
    );
    assert_eq!(
        store
            .blocklist_page("bl", Some(&pdq('c').to_uppercase()), usize::MAX)
            .await
            .unwrap(),
        [blocked('e', 1, None)]
    );
    assert_eq!(header().await.count, 6);
    // Another list's entries are its own.
    assert!(
        store
            .blocklist_page("bl2", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(all_changes(store, "bl2", (0, ""), 10).await.is_empty());

    // Writers on two connections, all at once: each write gets its own
    // version, one after another, and none is lost.
    let base = header().await.version;
    let writers: Vec<(&dyn Storage, Vec<BlockedHash>)> = (0..8u32)
        .map(|i| {
            let conn: &dyn Storage = if i % 2 == 0 { store } else { other };
            let hash = format!("{:064x}", 0xf000 + i);
            (
                conn,
                vec![BlockedHash {
                    hash,
                    category: 1,
                    reference: None,
                }],
            )
        })
        .collect();
    let write = |i: usize| writers[i].0.blocklist_apply("bl", &writers[i].1, &[], "w");
    let (w0, w1, w2, w3, w4, w5, w6, w7) = tokio::join!(
        write(0),
        write(1),
        write(2),
        write(3),
        write(4),
        write(5),
        write(6),
        write(7)
    );
    let mut versions: Vec<u64> = [w0, w1, w2, w3, w4, w5, w6, w7]
        .into_iter()
        .map(|r| {
            let r = r.unwrap();
            assert_eq!(r.changed, 1);
            r.version
        })
        .collect();
    versions.sort();
    assert_eq!(versions, (base + 1..=base + 8).collect::<Vec<_>>());
    let h = header().await;
    assert_eq!((h.version, h.count), (base + 8, 14));
    assert_eq!(all_entries(other, "bl", 5).await.len(), 14);
    let late = all_changes(other, "bl", (base + 1, ""), 3).await;
    assert_eq!(late.len(), 8);
    assert!(late.iter().all(|c| c.version > base && !c.removed));

    // Clearing a reference is a change too.
    let with_ref = blocked('a', 1, Some("case-9"));
    let without = blocked('a', 1, None);
    let on_bl3 = |adds: Vec<BlockedHash>| async move {
        store
            .blocklist_apply("bl3", &adds, &[], "admin")
            .await
            .unwrap()
    };
    let in_bl3 = |version, n| ListVersion {
        epoch: x.epoch.clone(),
        ..changed(version, n)
    };
    assert_eq!(on_bl3(vec![with_ref]).await, in_bl3(1, 1));
    assert_eq!(on_bl3(vec![without.clone()]).await, in_bl3(2, 1));
    assert_eq!(on_bl3(vec![without.clone()]).await, in_bl3(2, 0));
    assert_eq!(all_entries(store, "bl3", 5).await, [without]);
}

/// Removing a list's entries by reference, and tombstones without one.
async fn exercise_blocklist_references(store: &dyn Storage) {
    let refused = store
        .blocklist_remove_reference("refs", "case-1", "admin")
        .await;
    assert!(
        matches!(refused, Err(StorageError::NoSuchList(ref l)) if l == "refs"),
        "{refused:?}"
    );
    let created = store.blocklist_create("refs").await.unwrap();
    let changed = |version, changed| ListVersion {
        version,
        epoch: created.epoch.clone(),
        changed,
    };
    let refused = store.blocklist_remove_reference("refs", "", "admin").await;
    assert!(
        matches!(refused, Err(StorageError::Invalid(_))),
        "{refused:?}"
    );
    let apply = |adds: Vec<BlockedHash>, removes: Vec<String>| async move {
        store
            .blocklist_apply("refs", &adds, &removes, "admin")
            .await
            .unwrap()
    };
    let remove = |reference: &'static str| async move {
        store
            .blocklist_remove_reference("refs", reference, "admin")
            .await
            .unwrap()
    };
    let header = || async { store.blocklist_header("refs").await.unwrap().unwrap() };

    // Three entries with `case-1`, of two categories; others with another
    // reference, one differing only in case, and none.
    let adds = vec![
        blocked('1', 1, Some("case-1")),
        blocked('2', 2, Some("case-1")),
        blocked('3', 1, Some("case-1")),
        blocked('4', 1, Some("case-2")),
        blocked('5', 1, Some("Case-1")),
        blocked('6', 1, None),
    ];
    assert_eq!(apply(adds, vec![]).await, changed(1, 6));
    // One of them removed by hash: its tombstone keeps no reference.
    assert_eq!(apply(vec![], vec![pdq('3')]).await, changed(2, 1));
    // The changes after version 1 (past every hash of it).
    let tomb = all_changes(store, "refs", (1, &pdq('f')), 10).await;
    assert_eq!(
        tomb,
        [BlocklistChange {
            entry: blocked('3', 1, None),
            removed: true,
            version: 2,
        }]
    );

    // A reference no active entry has: nothing, and no version.
    assert_eq!(remove("case-9").await, (changed(2, 0), vec![]));
    // Every active entry with it, exactly, under one version.
    assert_eq!(
        remove("case-1").await,
        (changed(3, 2), vec![pdq('1'), pdq('2')])
    );
    let h = header().await;
    assert_eq!((h.version, h.count), (3, 3));
    assert_eq!(
        all_entries(store, "refs", 10).await,
        [
            blocked('4', 1, Some("case-2")),
            blocked('5', 1, Some("Case-1")),
            blocked('6', 1, None),
        ]
    );
    // Their tombstones keep their category, not their reference.
    assert_eq!(
        all_changes(store, "refs", (2, &pdq('f')), 10).await,
        [
            BlocklistChange {
                entry: blocked('1', 1, None),
                removed: true,
                version: 3,
            },
            BlocklistChange {
                entry: blocked('2', 2, None),
                removed: true,
                version: 3,
            },
        ]
    );
    // Again: nothing left with it.
    assert_eq!(remove("case-1").await, (changed(3, 0), vec![]));
    // Added back with it, it goes the same way.
    assert_eq!(
        apply(vec![blocked('1', 1, Some("case-1"))], vec![]).await,
        changed(4, 1)
    );
    assert_eq!(remove("case-1").await, (changed(5, 1), vec![pdq('1')]));

    // However many share it, in one version.
    let many: Vec<BlockedHash> = (0..300u32)
        .map(|i| BlockedHash {
            hash: format!("{:064x}", 0xa000 + i),
            category: 1,
            reference: Some("batch".into()),
        })
        .collect();
    assert_eq!(apply(many.clone(), vec![]).await, changed(6, 300));
    let (written, hashes) = remove("batch").await;
    assert_eq!(written, changed(7, 300));
    assert_eq!(
        hashes,
        many.iter().map(|e| e.hash.clone()).collect::<Vec<_>>()
    );
    let h = header().await;
    assert_eq!((h.version, h.count), (7, 3));
    // Another list's entries with it are its own.
    store.blocklist_create("refs2").await.unwrap();
    store
        .blocklist_apply("refs2", &[blocked('4', 1, Some("case-2"))], &[], "admin")
        .await
        .unwrap();
    assert_eq!(remove("case-2").await, (changed(8, 1), vec![pdq('4')]));
    assert_eq!(
        all_entries(store, "refs2", 10).await,
        [blocked('4', 1, Some("case-2"))]
    );
}

/// The list `old` with two entries with the reference `case-1`, before
/// [`assert_old_tombstones_cleared`]: the caller then removes `pdq('7')` by
/// hand, keeping its reference, as removals did before they cleared it.
async fn plant_old_tombstone_list(store: &dyn Storage) {
    store.blocklist_create("old").await.unwrap();
    store
        .blocklist_apply(
            "old",
            &[
                blocked('7', 1, Some("case-1")),
                blocked('8', 1, Some("case-1")),
            ],
            &[],
            "admin",
        )
        .await
        .unwrap();
}

/// After [`plant_old_tombstone_list`] and the hand-made tombstone: removal
/// by reference leaves it alone, and the migration clears its reference.
async fn assert_old_tombstones_cleared(store: &dyn Storage) {
    let (written, hashes) = store
        .blocklist_remove_reference("old", "case-1", "admin")
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (2, 1));
    assert_eq!(hashes, [pdq('8')]);
    let before = all_changes(store, "old", (0, ""), 10).await;
    assert_eq!(
        before[0].entry,
        blocked('7', 1, Some("case-1")),
        "an old tombstone"
    );
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let after = all_changes(store, "old", (0, ""), 10).await;
    assert_eq!(
        after,
        [
            BlocklistChange {
                entry: blocked('7', 1, None),
                removed: true,
                version: 1,
            },
            BlocklistChange {
                entry: blocked('8', 1, None),
                removed: true,
                version: 2,
            },
        ]
    );
    // Active entries keep theirs.
    assert_eq!(
        store.blocklist_get("refs", &pdq('5')).await.unwrap(),
        Some(blocked('5', 1, Some("Case-1")))
    );
}

/// Each token tries to claim L6 at the same moment.
async fn futures_lite_join(store: &dyn Storage, tokens: &[String]) -> Vec<Option<u32>> {
    let leases: Vec<Lease<'_>> = tokens
        .iter()
        .map(|t| lease(t, "R", Duration::from_secs(60)))
        .collect();
    let mut claims = Vec::new();
    for chunk in leases.chunks(3) {
        let (x, y, z) = tokio::join!(
            store.claim_task("L6", &chunk[0], ClaimMode::Expired, Duration::ZERO),
            store.claim_task("L6", &chunk[1], ClaimMode::Expired, Duration::ZERO),
            store.claim_task("L6", &chunk[2], ClaimMode::Expired, Duration::ZERO),
        );
        for r in [x, y, z] {
            // A conflicting claim may fail outright: it didn't take the task.
            claims.push(r.ok().flatten());
        }
    }
    claims
}

#[tokio::test]
async fn sqlite_backend_contract() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = SqliteConfig {
        path: dir.path().join("t.db").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let store = SqliteStorage::connect(&cfg).await.unwrap();
    exercise(&store).await;
    exercise_leases(&store).await;
    exercise_results(&store).await;
    exercise_webhook_claims(&store).await;
    exercise_auth(&store).await;
    exercise_delete(&store).await;
    let other = SqliteStorage::connect(&cfg).await.unwrap();
    exercise_delete_of_a_running_scan(&store, &other).await;
    exercise_deletes_racing_checkpoints(&store, &other).await;
    exercise_reads_during_a_delete(&store, &other).await;
    exercise_blocklist(&store, &other).await;
    exercise_blocklist_references(&store).await;
    // Blocklist rows of the wrong shape (written by hand) are left out, not
    // a failure of every read.
    let raw = sqlx::SqlitePool::connect(&format!("sqlite://{}", cfg.path))
        .await
        .unwrap();
    for (hash, category, removed, version, reference) in [
        (format!("{:064x}", 0xbad1), "'x'", "0", "99", "NULL"),
        (pdq('A'), "1", "0", "99", "NULL"),
        (format!("{:064x}", 0xbad2), "1", "0", "'x'", "NULL"),
        (format!("{:064x}", 0xbad3), "-1", "0", "99", "NULL"),
        (format!("{:064x}", 0xbad4), "1", "2", "99", "NULL"),
        (format!("{:064x}", 0xbad5), "1", "'x'", "99", "NULL"),
        (format!("{:064x}", 0xbad6), "1", "0", "99", "x'05'"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO pdq_entry (list, hash, category, removed, version, reference, updated_at)
             VALUES ('bl', '{hash}', {category}, {removed}, {version}, {reference}, 0)"
        )))
        .execute(&raw)
        .await
        .unwrap();
    }
    assert_blocklist_skips_malformed(&store).await;
    // A tombstone from before removals cleared the reference.
    plant_old_tombstone_list(&store).await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE pdq_entry SET removed = 1 WHERE list = 'old' AND hash = '{}'",
        pdq('7')
    )))
    .execute(&raw)
    .await
    .unwrap();
    sqlx::query("UPDATE pdq_list SET count = count - 1 WHERE list = 'old'")
        .execute(&raw)
        .await
        .unwrap();
    // A database from before that migration: without the reference index.
    sqlx::query("DROP INDEX idx_pdq_entry_reference")
        .execute(&raw)
        .await
        .unwrap();
    assert_old_tombstones_cleared(&store).await;
}

/// After [`exercise_blocklist`] and rows of the wrong shape planted in `bl`:
/// reads leave them out.
async fn assert_blocklist_skips_malformed(store: &dyn Storage) {
    assert_eq!(all_entries(store, "bl", 3).await.len(), 14);
    let version = store.blocklist_header("bl").await.unwrap().unwrap().version;
    let changes = all_changes(store, "bl", (0, ""), 3).await;
    assert_eq!(changes.len(), 16);
    assert!(changes.iter().all(|c| c.version <= version));
    // Nor is one read by its hash.
    for bad in [0xbad1, 0xbad2, 0xbad3, 0xbad5, 0xbad6] {
        let hash = format!("{bad:064x}");
        assert_eq!(
            store.blocklist_get("bl", &hash).await.unwrap(),
            None,
            "{hash}"
        );
    }
    assert!(
        store
            .blocklist_get("bl", &pdq('c'))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn surreal_backend_contract() {
    let Ok(url) = std::env::var("APOLLO_TEST_SURREAL_URL") else {
        assert!(
            std::env::var_os("APOLLO_TEST_REQUIRE_SURREAL").is_none(),
            "APOLLO_TEST_REQUIRE_SURREAL is set but APOLLO_TEST_SURREAL_URL is not"
        );
        eprintln!("skipping: set APOLLO_TEST_SURREAL_URL to run against SurrealDB");
        return;
    };
    let user = std::env::var("APOLLO_TEST_SURREAL_USER").ok();
    let password = std::env::var("APOLLO_TEST_SURREAL_PASS").ok();
    let database = format!("t{}_{}", std::process::id(), SystemTime::now().unix_nanos());
    let cfg = SurrealdbConfig {
        url: url.clone(),
        namespace: "apollo_test".into(),
        database: database.clone(),
        user: user.clone(),
        password: password.clone(),
    };
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let store = SurrealStorage::connect(&cfg).await.unwrap();
    let other_cfg = cfg.clone();
    let (raw_url, raw_user, raw_password, raw_db) = (
        url.clone(),
        user.clone(),
        password.clone(),
        database.clone(),
    );

    // Run the contract, then always drop the throwaway database.
    let outcome = tokio::spawn(async move {
        exercise(&store).await;
        exercise_leases(&store).await;
        exercise_results(&store).await;
        exercise_webhook_claims(&store).await;
        exercise_auth(&store).await;
        exercise_delete(&store).await;
        let other = SurrealStorage::connect(&other_cfg).await.unwrap();
        exercise_delete_of_a_running_scan(&store, &other).await;
        exercise_deletes_racing_checkpoints(&store, &other).await;
        exercise_reads_during_a_delete(&store, &other).await;
        exercise_blocklist(&store, &other).await;
        exercise_blocklist_references(&store).await;
        plant_old_tombstone_list(&store).await;
        // A revocation row of the wrong shape (written by hand) is left out,
        // not a failure of every read.
        let raw = surrealdb::engine::any::connect(raw_url).await.unwrap();
        if let (Some(username), Some(password)) = (raw_user, raw_password) {
            raw.signin(surrealdb::opt::auth::Root { username, password })
                .await
                .unwrap();
        }
        raw.use_ns("apollo_test").use_db(raw_db).await.unwrap();
        raw.query("CREATE revocation:['id', 'bad'] CONTENT { kind: 'id', value: 42 }")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(store.revocations().await.unwrap().len(), 2);
        // A delete that stopped after its first step (a crash, say) left a
        // tombstone with its data. It reads as empty, and deleting it again
        // removes the rest.
        let mut half = sample_task("half");
        half.items[0].content_hash = Some("half-c".into());
        store.create_task(&half, None, None).await.unwrap();
        let sample = Sample::frame(0, 0.0, Classification::default());
        let out = ModelOutput::Classification(Classification::default());
        store
            .append_samples("half", 0, "nsfw", &[sample], Fence::Unchecked)
            .await
            .unwrap();
        store
            .cache_store("half", "half-c", "m", "main", &out, Fence::Unchecked)
            .await
            .unwrap();
        raw.query("UPDATE task:half SET state = 'deleted'")
            .await
            .unwrap()
            .check()
            .unwrap();
        let tomb = store.get_task("half").await.unwrap().unwrap();
        assert_eq!(tomb.state, TaskState::Deleted);
        assert!(tomb.items.is_empty());
        let again = store.delete_task("half").await.unwrap().unwrap();
        assert!(again.deleted_now);
        assert_eq!(again.cache_entries, 1);
        assert!(
            store
                .load_samples("half", 0, "nsfw")
                .await
                .unwrap()
                .is_empty()
        );
        let mut resp = raw
            .query("SELECT VALUE idx FROM item WHERE task_id = 'half'")
            .await
            .unwrap();
        assert_eq!(resp.take::<Vec<i64>>(0).unwrap(), Vec::<i64>::new());
        assert_eq!(
            store.delete_task("half").await.unwrap(),
            Some(DeletedTask::default())
        );
        // A blocklist row of the wrong shape is left out too, and one whose fields don't match its id.
        let (h7, h8, h9) = (
            format!("{:064x}", 0xbad7),
            format!("{:064x}", 0xbad8),
            format!("{:064x}", 0xbad9),
        );
        for (id, list, hash, category, removed, version, reference) in [
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad1),
                "'x'",
                "false",
                "99",
                "NONE",
            ),
            (None, "'bl'", pdq('A'), "1", "false", "99", "NONE"),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad2),
                "1",
                "false",
                "'x'",
                "NONE",
            ),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad3),
                "-1",
                "false",
                "99",
                "NONE",
            ),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad5),
                "1",
                "'x'",
                "99",
                "NONE",
            ),
            (
                None,
                "'bl'",
                format!("{:064x}", 0xbad6),
                "1",
                "false",
                "99",
                "5",
            ),
            (None, "'other'", h7.clone(), "1", "false", "99", "NONE"),
            (Some(h8), "'bl'", h9, "1", "false", "99", "NONE"),
        ] {
            let id = id.unwrap_or_else(|| hash.clone());
            raw.query(format!(
                "CREATE pdq_entry:['bl', '{id}'] CONTENT {{
                    list: {list}, hash: '{hash}', category: {category}, removed: {removed},
                    version: {version}, reference: {reference}
                }}"
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
        }
        assert_blocklist_skips_malformed(&store).await;
        // A tombstone from before removals cleared the reference, in a
        // database from before that migration.
        raw.query(format!(
            "UPDATE pdq_entry:['old', '{}'] SET removed = true;
             UPDATE pdq_list:old SET count -= 1;
             DELETE migration:tombstone_references;",
            pdq('7')
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        assert_old_tombstones_cleared(&store).await;
        // It runs once: later starts leave the table alone.
        let h7 = pdq('7');
        raw.query(format!(
            "UPDATE pdq_entry:['old', '{h7}'] SET reference = 'case-1'"
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        store.migrate().await.unwrap();
        let mut kept = raw
            .query(format!(
                "SELECT VALUE reference FROM ONLY pdq_entry:['old', '{h7}']"
            ))
            .await
            .unwrap();
        let kept: Option<String> = kept.take(0).unwrap();
        assert_eq!(kept.as_deref(), Some("case-1"));
        // A write to a list whose header was broken by hand fails at once,
        // with the statement's own error: nothing to retry.
        raw.query("UPDATE pdq_list:bl3 SET version = 'x'")
            .await
            .unwrap()
            .check()
            .unwrap();
        let started = std::time::Instant::now();
        let broken = store
            .blocklist_apply("bl3", &[blocked('b', 1, None)], &[], "admin")
            .await;
        let Err(StorageError::Surreal(why)) = broken else {
            panic!("{broken:?}");
        };
        assert!(why.contains("Cannot perform addition"), "{why}");
        assert!(started.elapsed() < Duration::from_millis(500));
    })
    .await;

    let admin = surrealdb::engine::any::connect(url).await.unwrap();
    if let (Some(username), Some(password)) = (user, password) {
        admin
            .signin(surrealdb::opt::auth::Root { username, password })
            .await
            .unwrap();
    }
    admin.use_ns("apollo_test").await.unwrap();
    admin
        .query(format!("REMOVE DATABASE IF EXISTS `{database}`"))
        .await
        .unwrap()
        .check()
        .unwrap();

    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic.into_panic());
    }
}
