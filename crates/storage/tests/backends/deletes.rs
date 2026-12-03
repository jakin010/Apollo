use std::time::{Duration, SystemTime};

use apollo_domain::{
    Classification, Input, ItemState, ModelOutput, ModelResult, Prediction, Sample, SystemTimeExt,
    TaskState,
};
use apollo_storage::{ClaimMode, DeletedTask, Fence, Held, Renewal, Storage, TaskQuery};

use crate::leases::claimable;
use crate::webhooks::has;
use crate::{OPEN, lease, query, sample_task};

/// Deleting a task: its data goes, with the cache entries made from its
/// content; a tombstone keeps its id, owner and request id (found by the
/// key, not listed unless asked for) until retention; no runner's write
/// lands after it.
pub(super) async fn exercise_delete(store: &dyn Storage) {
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
pub(super) async fn exercise_deletes_racing_checkpoints(store: &dyn Storage, other: &dyn Storage) {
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
pub(super) async fn exercise_delete_of_a_running_scan(store: &dyn Storage, other: &dyn Storage) {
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
pub(super) async fn exercise_reads_during_a_delete(store: &dyn Storage, other: &dyn Storage) {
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
