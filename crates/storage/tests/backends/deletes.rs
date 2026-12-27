//! Task deletes and retention.

use std::time::{Duration, SystemTime};

use apollo_domain::slot::Slot;
use apollo_domain::task::{Input, MediaKind, RunProfile, StepState, Task, TaskKind};
use apollo_domain::value::{Classification, Prediction, Sample, TextOutput, Value};
use apollo_domain::{SystemTimeExt, TaskError, TaskState};
use apollo_storage::backends::{SqliteStorage, SurrealStorage};
use apollo_storage::dto::{DeletedTask, TaskInput, TaskQuery, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::{SqliteScratch, StorageTestExt, SurrealScratch};
use apollo_storage::{ClaimMode, ClaimQuery, Delivery, Fence, Finish, Finished, Held, Renewal};

use super::results::{TOKEN, claimed_task, lease, slot};
use super::{Backend, Raw, on_every_backend};

/// Pending for any receiver, and nobody's to deliver.
const OPEN: Delivery<'static> = Delivery::Open { target: None };

fn output() -> Value {
    Value::Classification(Classification::new(vec![Prediction::new(1, "one", 0.9)]))
}

/// A finished result of the content `content_hash`, if any.
fn done(content_hash: Option<&str>) -> Update {
    Update {
        model: "nsfw".parse().unwrap(),
        from_model: None,
        state: StepState::Done,
        value: Some(output()),
        triggered: Vec::new(),
        content_hash: content_hash.map(str::to_string),
        low_quality: false,
        mr1: Some("mr1-a".into()),
        complete: true,
        basis: None,
        error: None,
        retries: 0,
    }
}

/// A finished result holding `text`, of no content hash.
fn read(text: &TextOutput) -> Update {
    Update {
        value: Some(Value::Text(text.clone())),
        ..done(None)
    }
}

/// A video's text of several parts, one of them twice.
fn video_text() -> TextOutput {
    TextOutput::from_frames([
        (0.0, "first caption"),
        (1.0, "second caption"),
        (2.0, ""),
        (3.0, "first caption"),
    ])
}

/// Replaces the stored output of the task `id`'s `step` on `part` by hand.
pub(crate) async fn plant_output(
    backend: &Backend, id: &str, part: u32, step: &str, output_json: &str,
) {
    let unit = format!("part:{part}");
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let planted = sqlx::query(
                "UPDATE results SET output_json = ? WHERE task_id = ? AND unit = ? AND step = ?",
            )
            .bind(output_json)
            .bind(id)
            .bind(unit)
            .bind(step)
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(planted.rows_affected(), 1);
        }
        Raw::Surreal { client, .. } => {
            let planted: Vec<String> = client
                .query(
                    "UPDATE type::record('results', [$id, $unit, $step])
                     SET output_json = $output RETURN VALUE output_json",
                )
                .bind(("id", id.to_string()))
                .bind(("unit", unit))
                .bind(("step", step.to_string()))
                .bind(("output", output_json.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            assert_eq!(planted, [output_json]);
        }
    }
}

fn running() -> Update {
    Update {
        state: StepState::Running,
        value: None,
        complete: false,
        ..done(None)
    }
}

fn frame(index: u32) -> Sample {
    Sample {
        index,
        start: f64::from(index),
        end: f64::from(index),
        classification: Classification::default(),
    }
}

fn frames(indexes: impl IntoIterator<Item = u32>) -> Vec<Sample> {
    indexes.into_iter().map(frame).collect()
}

/// Creates the task `id`, processing without a claim, reading `input`.
async fn task_reading(store: &dyn Storage, id: &str, input: Input) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    store.create_plain(&task, input, None).await;
    store.hold_plain(id, Fence::Unchecked).await;
}

/// Creates the task `id` claimed as `token` on a store of its own.
async fn claimed_on(store: &dyn Storage, id: &str, token: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    store
        .create_plain(&task, Input::Text("t".into()), Some(&lease(token)))
        .await;
}

/// The tables that hold a task's data, in the order of [`rows_of`].
const TASK_TABLES: [&str; 6] = [
    "task_inputs", "results", "samples", "outbox", "judgements", "task_refs",
];

/// How many records of the task `id` each of [`TASK_TABLES`] holds.
pub(crate) async fn rows_of(backend: &Backend, id: &str) -> [i64; 6] {
    let mut counts = [0; 6];
    for (count, table) in counts.iter_mut().zip(TASK_TABLES) {
        *count = match &backend.raw {
            Raw::Sqlite { pool, .. } => sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE task_id = ?"
            )))
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap(),
            Raw::Surreal { client, .. } => client
                .query(format!(
                    "RETURN array::len((SELECT VALUE id FROM {table} WHERE task_id = $id))"
                ))
                .bind(("id", id.to_string()))
                .await
                .unwrap()
                .take::<Option<i64>>(0)
                .unwrap()
                .unwrap(),
        };
    }
    counts
}

/// Sets the state of the task `id` by hand, writing nothing else.
async fn plant_state(backend: &Backend, id: &str, state: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query("UPDATE tasks SET state = ? WHERE id = ?")
                .bind(state)
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE type::record('tasks', $id) SET state = $state")
                .bind(("id", id.to_string()))
                .bind(("state", state.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// Sets when the task `id` was last updated by hand, writing nothing else.
async fn plant_updated_at(backend: &Backend, id: &str, updated_at: i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query("UPDATE tasks SET updated_at = ? WHERE id = ?")
                .bind(updated_at)
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE type::record('tasks', $id) SET updated_at = $updated_at")
                .bind(("id", id.to_string()))
                .bind(("updated_at", updated_at))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

async fn cached(backend: &Backend, content_hash: &str, sr1: &str) -> bool {
    backend
        .store
        .cache_lookup(content_hash, "m", sr1, 0)
        .await
        .unwrap()
        .is_some()
}

async fn url_hint(backend: &Backend, url_hash: &str) -> Option<String> {
    backend
        .store
        .url_cache_lookup(url_hash, "m", "main", 0)
        .await
        .unwrap()
}

/// Whether a claim in any mode would find or take the task `id`.
async fn claimable(store: &dyn Storage, id: &str) -> bool {
    for mode in [ClaimMode::Open, ClaimMode::Expired, ClaimMode::Force] {
        let found = store
            .claimable_tasks(&ClaimQuery::new(mode, "node-a", Duration::ZERO, 100))
            .await
            .unwrap();
        if found.iter().any(|c| c.id == id) {
            return true;
        }
        let claimed = store
            .claim_task(id, &lease("claim-2"), mode, Duration::ZERO)
            .await
            .unwrap();
        if claimed.is_some() {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn a_delete_leaves_a_tombstone_and_removes_the_data_and_cache_of_the_task() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let fence = Fence::Claim(TOKEN);
        let mut task = Task::new(
            "d1",
            TaskKind::Classify,
            "rev-1",
            RunProfile::Normal,
            Some("deleter".into()),
        );
        task.request_id = Some("req-d".into());
        task.request_hash = Some("hash-d".into());
        task.metadata.insert("record".into(), "7".into());
        let input = TaskInput::new(Input::Bytes {
            path: "/uploads/d1.bin".into(),
            kind: MediaKind::Image,
        });
        store
            .create_task(&task, &input, None, Some(&lease(TOKEN)), Some("node-a"))
            .await
            .unwrap();
        store.hold_plain("d1", fence).await;
        let batch = [
            (slot(0, "nsfw"), done(Some("c1"))),
            (slot(1, "nsfw"), done(Some("c1"))),
            (slot(2, "nsfw"), running()),
        ];
        assert!(store.write_batch("d1", fence, &batch).await.unwrap());
        let scan = slot(2, "nsfw");
        assert!(
            store
                .append_samples("d1", &scan, "mr1-a", &frames(0..3), fence)
                .await
                .unwrap()
        );
        // Its content's cache entries, and another content's.
        for (content, url) in [("c1", "u1"), ("c2", "u2")] {
            for sr1 in ["main", "other"] {
                assert!(
                    store
                        .cache_store("d1", content, "m", sr1, &output(), fence)
                        .await
                        .unwrap()
                );
            }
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
            },
            "{name}"
        );
        let tomb = store.get_task("d1").await.unwrap().unwrap();
        assert_eq!(tomb.state, TaskState::Deleted, "{name}");
        assert!(tomb.metadata.is_empty(), "{name}");
        assert_eq!(tomb.owner.as_deref(), Some("deleter"), "{name}");
        assert_eq!(tomb.request_id.as_deref(), Some("req-d"), "{name}");
        assert_eq!(tomb.created_at, before.created_at, "{name}");
        assert!(tomb.updated_at >= before.updated_at, "{name}");
        assert_eq!(tomb.finished_at, None, "{name}");
        assert_eq!(tomb.request_hash, None, "{name}");
        // The key still finds it.
        let found = store.task_by_request(Some("deleter"), "req-d").await;
        let found = found.unwrap().unwrap();
        assert_eq!(found.task_id, "d1", "{name}");
        assert_eq!(found.request_hash, None, "{name}");
        // Its data is gone.
        assert_eq!(rows_of(&backend, "d1").await, [0; 6], "{name}");
        assert!(store.task_input("d1").await.unwrap().is_none(), "{name}");
        assert!(store.results("d1").await.unwrap().is_empty(), "{name}");
        assert!(store.load_samples("d1", &scan).await.unwrap().is_empty());
        // So are the cache entries of its content (every sr1), and the URL
        // hints pointing at it; another content's stay.
        for sr1 in ["main", "other"] {
            assert!(!cached(&backend, "c1", sr1).await, "{name}");
            assert!(cached(&backend, "c2", sr1).await, "{name}");
        }
        assert_eq!(url_hint(&backend, "u1").await, None, "{name}");
        assert_eq!(url_hint(&backend, "u2").await.as_deref(), Some("c2"));

        // The runner's claim is gone: none of its writes lands.
        assert!(!store.write_batch("d1", fence, &batch).await.unwrap());
        assert!(
            !store
                .append_samples("d1", &scan, "mr1-a", &frames(3..5), fence)
                .await
                .unwrap()
        );
        assert!(
            !store
                .cache_store("d1", "c1", "m", "main", &output(), fence)
                .await
                .unwrap()
        );
        assert!(
            !store
                .url_cache_store("d1", "u1", "m", "main", "c1", fence)
                .await
                .unwrap()
        );
        for finish in [fence, Fence::Unchecked] {
            let finished = store
                .finish_plain("d1", TaskState::Completed, None, finish, OPEN)
                .await;
            assert_eq!(finished, Finished::NotHeld, "{name}");
        }
        for state in [TaskState::Queued, TaskState::Processing] {
            assert!(!store.set_task_state("d1", state, fence).await.unwrap());
            assert!(
                !store
                    .set_task_state("d1", state, Fence::Unchecked)
                    .await
                    .unwrap()
            );
        }
        assert!(
            !store.request_cancel("d1").await.unwrap().is_stored(),
            "{name}"
        );
        let held = Held {
            task_id: "d1".into(),
            token: TOKEN.into(),
        };
        let renewed = store
            .renew_claims(std::slice::from_ref(&held), Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(renewed, [Renewal::Lost], "{name}");
        assert_eq!(store.release_claims(&[held]).await.unwrap(), 0, "{name}");
        assert!(!claimable(store, "d1").await, "{name}");
        // Nothing came back.
        assert_eq!(rows_of(&backend, "d1").await, [0; 6], "{name}");
        assert!(!cached(&backend, "c1", "main").await, "{name}");
        assert_eq!(url_hint(&backend, "u1").await, None, "{name}");
        assert_eq!(store.get_task("d1").await.unwrap().unwrap(), tomb, "{name}");

        // Idempotent: a tombstone is left as it is.
        assert_eq!(
            store.delete_task("d1").await.unwrap(),
            Some(DeletedTask::default()),
            "{name}"
        );
        assert_eq!(store.get_task("d1").await.unwrap().unwrap(), tomb, "{name}");
        assert_eq!(store.delete_task("missing").await.unwrap(), None, "{name}");

        // Nor does a finished task's tombstone keep how it ended.
        let error = TaskError::fetch("no answer from https://example.com/a.png");
        for (id, state, error) in [
            ("completed", TaskState::Completed, None),
            ("failed", TaskState::Failed, Some(&error)),
        ] {
            let mut task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
            task.request_id = Some(format!("req-{id}"));
            task.request_hash = Some(format!("hash-{id}"));
            store
                .create_plain(&task, Input::Text("t".into()), None)
                .await;
            store.hold_plain(id, Fence::Unchecked).await;
            let finished = store
                .finish_task(
                    id,
                    Fence::Unchecked,
                    OPEN,
                    &Finish {
                        error: error.cloned(),
                        threshold_version: Some(7),
                        ..Finish::new(state)
                    },
                )
                .await
                .unwrap();
            assert_eq!(finished, Finished::Written, "{name}: {id}");
            let before = store.get_task(id).await.unwrap().unwrap();
            assert_eq!(before.request_hash, task.request_hash, "{name}: {id}");
            assert_eq!(before.error.as_ref(), error, "{name}: {id}");
            assert_eq!(before.threshold_version, Some(7), "{name}: {id}");

            assert!(store.delete_task(id).await.unwrap().unwrap().deleted_now);
            let tomb = store.get_task(id).await.unwrap().unwrap();
            let kept = Task {
                state: TaskState::Deleted,
                request_hash: None,
                error: None,
                threshold_version: None,
                deadline_at: None,
                finished_at: None,
                updated_at: tomb.updated_at,
                ..before
            };
            assert_eq!(tomb, kept, "{name}: {id}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_second_delete_of_a_clean_tombstone_changes_nothing() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        task_reading(store, "d1", Input::Text("t".into())).await;
        assert!(store.delete_task("d1").await.unwrap().unwrap().deleted_now);
        // Long ago, so a write of the time now would show.
        plant_updated_at(&backend, "d1", 1000).await;
        let tomb = store.get_task("d1").await.unwrap().unwrap();
        assert_eq!(tomb.updated_at, 1000, "{name}");
        assert_eq!(
            store.delete_task("d1").await.unwrap(),
            Some(DeletedTask::default()),
            "{name}"
        );
        assert_eq!(store.get_task("d1").await.unwrap().unwrap(), tomb, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_delete_removes_the_cache_entries_of_the_texts_a_task_read() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let unchecked = Fence::Unchecked;
        task_reading(store, "v1", Input::Text("t".into())).await;
        let video = video_text();
        let still = TextOutput::still("a still's text");
        let batch = [
            (slot(0, "ocr"), read(&video)),
            (slot(1, "ocr"), read(&still)),
            (slot(2, "ocr"), read(&TextOutput::still("unreadable"))),
            (slot(3, "ocr"), read(&TextOutput::still("cut off"))),
            (slot(4, "ocr"), running()),
            (slot(0, "nsfw"), done(Some("c1"))),
        ];
        assert!(store.write_batch("v1", unchecked, &batch).await.unwrap());
        plant_output(&backend, "v1", 2, "ocr", "not JSON").await;
        plant_output(&backend, "v1", 3, "ocr", r#"{"Text":{"text":"cut"#).await;
        let finished = store
            .finish_plain("v1", TaskState::Completed, None, unchecked, OPEN)
            .await;
        assert_eq!(finished, Finished::Written, "{name}");

        // The whole text, its two distinct parts, the still, and `c1`.
        let mut hashes = video.content_hashes();
        assert_eq!(hashes.len(), 3);
        hashes.extend(still.content_hashes());
        hashes.insert("c1".into());
        let other = TextOutput::still("another text").content_hashes();
        for hash in hashes.iter().chain(&other) {
            assert!(
                store
                    .cache_store("v1", hash, "m", "main", &output(), unchecked)
                    .await
                    .unwrap()
            );
            assert!(
                store
                    .url_cache_store("v1", &format!("u-{hash}"), "m", "main", hash, unchecked)
                    .await
                    .unwrap()
            );
        }

        let deleted = store.delete_task("v1").await.unwrap().unwrap();
        assert!(deleted.deleted_now, "{name}");
        assert_eq!(deleted.cache_entries, 10, "{name}");
        for hash in &hashes {
            assert!(!cached(&backend, hash, "main").await, "{name}: {hash}");
            assert_eq!(url_hint(&backend, &format!("u-{hash}")).await, None);
        }
        for hash in &other {
            assert!(cached(&backend, hash, "main").await, "{name}");
            let hint = url_hint(&backend, &format!("u-{hash}")).await;
            assert_eq!(hint.as_ref(), Some(hash), "{name}");
        }
        assert_eq!(rows_of(&backend, "v1").await, [0; 6], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_task_that_never_ran_is_deleted_and_tombstones_are_listed_only_by_name() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        task_reading(store, "other", Input::Text("t".into())).await;
        assert!(
            store
                .cache_store("other", "c2", "m", "main", &output(), Fence::Unchecked)
                .await
                .unwrap()
        );
        for id in ["d1", "d2"] {
            let mut task = Task::new(
                id,
                TaskKind::Classify,
                "rev-1",
                RunProfile::Normal,
                Some("deleter".into()),
            );
            task.request_id = Some(format!("req-{id}"));
            store
                .create_plain(&task, Input::Text("t".into()), None)
                .await;
            let deleted = store.delete_task(id).await.unwrap().unwrap();
            assert_eq!(
                deleted,
                DeletedTask {
                    deleted_now: true,
                    uploads: Vec::new(),
                    cache_entries: 0,
                },
                "{name}"
            );
        }
        assert!(cached(&backend, "c2", "main").await, "{name}");

        let mine = TaskQuery {
            owner: Some(Some("deleter".into())),
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        };
        assert!(store.list_tasks(&mine).await.unwrap().tasks.is_empty());
        let listed = store
            .list_tasks(&TaskQuery {
                states: vec![TaskState::Deleted],
                ..mine.clone()
            })
            .await
            .unwrap();
        let ids: Vec<&str> = listed.tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["d2", "d1"], "{name}");
        let counts = store.count_tasks_by_state().await.unwrap();
        assert!(
            counts.contains(&(TaskState::Deleted, 2)),
            "{name}: {counts:?}"
        );
        // The request id stays taken by the tombstone.
        let mut again = Task::new(
            "d3",
            TaskKind::Classify,
            "rev-1",
            RunProfile::Normal,
            Some("deleter".into()),
        );
        again.request_id = Some("req-d1".into());
        let taken = store
            .create_task(
                &again,
                &TaskInput::new(Input::Text("t".into())),
                None,
                None,
                None,
            )
            .await;
        assert!(taken.is_err(), "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_delete_removes_the_pending_finished_event_of_the_task() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        for id in ["f1", "f2"] {
            task_reading(store, id, Input::Text("t".into())).await;
            let finished = store
                .finish_plain(id, TaskState::Completed, None, Fence::Unchecked, OPEN)
                .await;
            assert_eq!(finished, Finished::Written, "{name}");
        }
        assert_eq!(store.count_pending_events().await.unwrap(), 2, "{name}");
        let deleted = store.delete_task("f1").await.unwrap().unwrap();
        assert!(deleted.deleted_now, "{name}");
        let pending = store.pending_events().await.unwrap();
        let ids: Vec<&str> = pending.iter().map(|e| e.task_id.as_str()).collect();
        assert_eq!(ids, ["f2"], "{name}");
        assert_eq!(rows_of(&backend, "f1").await, [0; 6], "{name}");
        let tomb = store.get_task("f1").await.unwrap().unwrap();
        assert_eq!(tomb.state, TaskState::Deleted, "{name}");
        assert_eq!(tomb.finished_at, None, "{name}");
        // A finish can't come back after the delete.
        let again = store
            .finish_plain("f1", TaskState::Failed, None, Fence::Unchecked, OPEN)
            .await;
        assert_eq!(again, Finished::NotHeld, "{name}");
        assert_eq!(store.count_pending_events().await.unwrap(), 1, "{name}");
    })
    .await;
}

#[tokio::test]
async fn retention_removes_finished_tasks_and_old_tombstones_with_every_row_they_own() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        store.put_revision("rev-1", b"plan").await.unwrap();
        // A finished task, a tombstone, and two unfinished tasks, each with
        // results and samples.
        for id in ["done", "gone", "queued", "running"] {
            claimed_task(&backend, id).await;
            let fence = Fence::Claim(TOKEN);
            let batch = [(slot(0, "nsfw"), done(Some(&format!("c-{id}"))))];
            assert!(store.write_batch(id, fence, &batch).await.unwrap());
            assert!(
                store
                    .append_samples(id, &slot(0, "nsfw"), "mr1-a", &frames(0..2), fence)
                    .await
                    .unwrap()
            );
        }
        let finished = store
            .finish_plain("done", TaskState::Completed, None, Fence::Unchecked, OPEN)
            .await;
        assert_eq!(finished, Finished::Written, "{name}");
        assert!(
            store
                .delete_task("gone")
                .await
                .unwrap()
                .unwrap()
                .deleted_now
        );
        store
            .set_task_state("running", TaskState::Processing, Fence::Unchecked)
            .await
            .unwrap();
        assert_eq!(
            rows_of(&backend, "done").await,
            [1, 1, 2, 1, 0, 0],
            "{name}"
        );

        // Nothing is old enough yet.
        let now = SystemTime::now().unix_secs();
        assert_eq!(store.purge_finished_before(now - 3600).await.unwrap(), 0);
        assert!(store.get_task("done").await.unwrap().is_some(), "{name}");
        assert!(store.get_task("gone").await.unwrap().is_some(), "{name}");

        assert_eq!(store.purge_finished_before(now + 10).await.unwrap(), 2);
        for id in ["done", "gone"] {
            assert!(store.get_task(id).await.unwrap().is_none(), "{name}");
            assert_eq!(rows_of(&backend, id).await, [0; 6], "{name}: {id}");
        }
        assert_eq!(store.count_pending_events().await.unwrap(), 0, "{name}");
        for id in ["queued", "running"] {
            assert!(store.get_task(id).await.unwrap().is_some(), "{name}");
            assert_eq!(
                rows_of(&backend, id).await,
                [1, 1, 2, 0, 0, 0],
                "{name}: {id}"
            );
        }
        // Plan revisions are shared by tasks: they stay, and so does the
        // cache.
        assert!(store.revision("rev-1").await.unwrap().is_some(), "{name}");
        // Nothing was left behind: the id can be used again from scratch.
        task_reading(store, "done", Input::Text("t".into())).await;
        assert!(store.results("done").await.unwrap().is_empty(), "{name}");
        assert_eq!(
            rows_of(&backend, "done").await,
            [1, 0, 0, 0, 0, 0],
            "{name}"
        );
        assert_eq!(store.purge_finished_before(now + 10).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn retention_frees_the_request_id_of_a_tombstone() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let mut task = Task::new(
            "d1",
            TaskKind::Classify,
            "rev-1",
            RunProfile::Normal,
            Some("deleter".into()),
        );
        task.request_id = Some("req-d".into());
        let input = Input::Text("t".into());
        store.create_plain(&task, input.clone(), None).await;
        store.delete_task("d1").await.unwrap().unwrap();
        let now = SystemTime::now().unix_secs();
        assert_eq!(store.purge_finished_before(now + 10).await.unwrap(), 1);
        let found = store.task_by_request(Some("deleter"), "req-d").await;
        assert!(found.unwrap().is_none(), "{name}");
        task.id = "d2".into();
        store.create_plain(&task, input, None).await;
    })
    .await;
}

#[tokio::test]
async fn a_tombstone_left_with_data_is_completed_by_a_repeat_delete() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        // A tombstone that still has its data, as a delete on SurrealDB that
        // stopped after its first step (a crash, say) leaves it.
        task_reading(
            store,
            "half",
            Input::Bytes {
                path: "/uploads/half.bin".into(),
                kind: MediaKind::Video,
            },
        )
        .await;
        let batch = [(slot(0, "nsfw"), done(Some("half-c")))];
        let unchecked = Fence::Unchecked;
        assert!(store.write_batch("half", unchecked, &batch).await.unwrap());
        let scan = slot(0, "nsfw");
        assert!(
            store
                .append_samples("half", &scan, "mr1-a", &frames(0..2), unchecked)
                .await
                .unwrap()
        );
        assert!(
            store
                .cache_store("half", "half-c", "m", "main", &output(), unchecked)
                .await
                .unwrap()
        );
        let finished = store
            .finish_plain("half", TaskState::Completed, None, unchecked, OPEN)
            .await;
        assert_eq!(finished, Finished::Written, "{name}");
        plant_state(&backend, "half", "deleted").await;
        assert_eq!(
            rows_of(&backend, "half").await,
            [1, 1, 2, 1, 0, 0],
            "{name}"
        );

        let again = store.delete_task("half").await.unwrap().unwrap();
        assert_eq!(
            again,
            DeletedTask {
                deleted_now: true,
                uploads: vec!["/uploads/half.bin".into()],
                cache_entries: 1,
            },
            "{name}"
        );
        assert_eq!(rows_of(&backend, "half").await, [0; 6], "{name}");
        assert!(!cached(&backend, "half-c", "main").await, "{name}");
        assert_eq!(
            store.delete_task("half").await.unwrap(),
            Some(DeletedTask::default()),
            "{name}"
        );

        // One row left is enough.
        task_reading(store, "input", Input::Text("t".into())).await;
        plant_state(&backend, "input", "deleted").await;
        let again = store.delete_task("input").await.unwrap().unwrap();
        assert!(again.deleted_now, "{name}");
        assert_eq!(rows_of(&backend, "input").await, [0; 6], "{name}");
    })
    .await;
}

#[tokio::test]
async fn surreal_a_delete_whose_second_step_fails_is_completed_by_a_repeat() {
    on_every_backend(|backend| async move {
        let Raw::Surreal { client, .. } = &backend.raw else {
            return;
        };
        let store = &*backend.store;
        let unchecked = Fence::Unchecked;
        // A second step that fails leaves the tombstone with its data; a
        // repeat delete removes the rest.
        task_reading(store, "stuck", Input::Text("t".into())).await;
        let text = video_text();
        let batch = [(
            slot(0, "ocr"),
            Update {
                content_hash: Some("stuck-c".into()),
                ..read(&text)
            },
        )];
        assert!(store.write_batch("stuck", unchecked, &batch).await.unwrap());
        let mut hashes = text.content_hashes();
        hashes.insert("stuck-c".into());
        for hash in &hashes {
            assert!(
                store
                    .cache_store("stuck", hash, "m", "main", &output(), unchecked)
                    .await
                    .unwrap()
            );
        }
        client
            .query(
                "DEFINE EVENT refuse_delete ON TABLE results WHEN $event = 'DELETE'
                 THEN { THROW 'refused' }",
            )
            .await
            .and_then(surrealdb::IndexedResults::check)
            .unwrap();
        assert!(store.delete_task("stuck").await.is_err());
        let tomb = store.get_task("stuck").await.unwrap().unwrap();
        assert_eq!(tomb.state, TaskState::Deleted);
        assert_eq!(rows_of(&backend, "stuck").await, [1, 1, 0, 0, 0, 0]);
        for hash in &hashes {
            assert!(cached(&backend, hash, "main").await, "{hash}");
        }
        client
            .query("REMOVE EVENT refuse_delete ON TABLE results")
            .await
            .and_then(surrealdb::IndexedResults::check)
            .unwrap();
        let again = store.delete_task("stuck").await.unwrap().unwrap();
        assert!(again.deleted_now);
        assert_eq!(again.cache_entries, 4);
        assert_eq!(rows_of(&backend, "stuck").await, [0; 6]);
        for hash in &hashes {
            assert!(!cached(&backend, hash, "main").await, "{hash}");
        }
        assert_eq!(
            store.delete_task("stuck").await.unwrap(),
            Some(DeletedTask::default())
        );
    })
    .await;
}

/// Runs `body` with each backend's store and a second store on the same
/// database (a connection of its own, as another instance has).
async fn with_two_connections<F, Fut>(body: F)
where
    F: Fn(&'static str, std::sync::Arc<dyn Storage>, std::sync::Arc<dyn Storage>) -> Fut,
    Fut: Future<Output = ()>,
{
    let sqlite = SqliteScratch::create().await;
    let other = SqliteStorage::connect(&sqlite.config()).await.unwrap();
    body("sqlite", sqlite.store(), std::sync::Arc::new(other)).await;
    drop(sqlite);

    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let other = SurrealStorage::connect(&scratch.config()).await.unwrap();
            body("surreal", scratch.store(), std::sync::Arc::new(other)).await;
        })
        .await;
}

/// A delete while the task's run keeps saving checkpoints (through `other`):
/// it goes through, takes every sample, and no later checkpoint is written.
#[tokio::test]
async fn a_delete_of_a_running_scan_goes_through_and_stops_its_checkpoints() {
    with_two_connections(|name, store, other| async move {
        let fence = Fence::Claim(TOKEN);
        claimed_on(&*store, "scan", TOKEN).await;
        let scan = slot(0, "nsfw");
        let batch = [(scan.clone(), running())];
        assert!(store.write_batch("scan", fence, &batch).await.unwrap());
        for chunk in (0..6000).collect::<Vec<u32>>().chunks(1000) {
            let samples = frames(chunk.iter().copied());
            assert!(
                store
                    .append_samples("scan", &scan, "mr1-a", &samples, fence)
                    .await
                    .unwrap()
            );
        }
        // A checkpoint every few milliseconds, until one isn't written.
        let running = tokio::sync::Notify::new();
        let run = async {
            let mut written = 0u32;
            for i in 6000u32.. {
                match other
                    .append_samples("scan", &scan, "mr1-a", &[frame(i)], fence)
                    .await
                {
                    Ok(true) => {
                        written += 1;
                        if written == 1 {
                            running.notify_one();
                        }
                    }
                    Ok(false) => break,
                    // A checkpoint may lose to a concurrent write; the next
                    // one goes on.
                    Err(_) => {}
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            written
        };
        // The delete starts once a checkpoint is in, so a slow server can't
        // make it win before the run starts.
        let delete = async {
            running.notified().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            store.delete_task("scan").await
        };
        let (written, deleted) =
            tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(run, delete) })
                .await
                .expect("the scan is stopped by the delete");
        assert!(written > 0, "{name}: the scan was running");
        assert!(deleted.unwrap().unwrap().deleted_now, "{name}");
        assert!(store.load_samples("scan", &scan).await.unwrap().is_empty());
        assert!(store.results("scan").await.unwrap().is_empty(), "{name}");
        let state = store.get_task("scan").await.unwrap().unwrap().state;
        assert_eq!(state, TaskState::Deleted, "{name}");
    })
    .await;
}

/// Deletes racing a run that saves checkpoints and batches as fast as it can
/// (through `other`): a write in progress as the task is deleted either lands
/// before the delete, which removes it, or is refused.
#[tokio::test]
async fn deletes_racing_checkpoints_leave_nothing_behind() {
    with_two_connections(|name, store, other| async move {
        for round in 0..30u32 {
            let id = format!("race-{round}");
            let token = format!("tok-race-{round}");
            let fence = Fence::Claim(&token);
            claimed_on(&*store, &id, &token).await;
            let scan = slot(0, "nsfw");
            let running = tokio::sync::Notify::new();
            let run = async {
                let mut written = 0u32;
                for i in 0u32.. {
                    let samples = frames((0..20).map(|k| i * 20 + k));
                    let checkpoint = other
                        .append_samples(&id, &scan, "mr1-a", &samples, fence)
                        .await;
                    let content = format!("c-{round}-{i}");
                    let batch: [(Slot, Update); 1] = [(scan.clone(), done(Some(&content)))];
                    let results = other.write_batch(&id, fence, &batch).await;
                    match (checkpoint, results) {
                        (Ok(false), _) | (_, Ok(false)) => break,
                        (Ok(true), Ok(true)) => {
                            written += 1;
                            if written == 1 {
                                running.notify_one();
                            }
                        }
                        // It may lose to the delete; the next one is refused.
                        _ => {}
                    }
                }
                written
            };
            let delete = async {
                running.notified().await;
                tokio::time::sleep(Duration::from_millis(u64::from(round % 7))).await;
                store.delete_task(&id).await
            };
            let (written, deleted) =
                tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(run, delete) })
                    .await
                    .expect("the run is stopped by the delete");
            assert!(written > 0, "{name} round {round}: the run was running");
            assert!(deleted.unwrap().unwrap().deleted_now, "{name}");
            let left = store.load_samples(&id, &scan).await.unwrap();
            assert!(left.is_empty(), "{name} round {round}: {} left", left.len());
            assert!(store.results(&id).await.unwrap().is_empty(), "{name}");
        }
    })
    .await;
}

/// A task read while it is deleted is the whole task or the tombstone, never
/// part of one, and once the delete returns its data reads as gone.
#[tokio::test]
async fn reads_during_a_delete_see_the_whole_task_or_the_tombstone() {
    with_two_connections(|name, store, other| async move {
        for n in 0..40u64 {
            let id = format!("read-{n}");
            let mut task = Task::new(&id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
            task.metadata.insert("record".into(), n.to_string());
            store
                .create_plain(&task, Input::Text("t".into()), None)
                .await;
            store.hold_plain(&id, Fence::Unchecked).await;
            let batch: Vec<(Slot, Update)> = (0..4)
                .map(|part| (slot(part, "nsfw"), done(Some("c"))))
                .collect();
            assert!(
                store
                    .write_batch(&id, Fence::Unchecked, &batch)
                    .await
                    .unwrap()
            );
            let whole = store.get_task(&id).await.unwrap().unwrap();
            let reads = async {
                loop {
                    let read = other.get_task(&id).await.unwrap().unwrap();
                    if read.state == TaskState::Deleted {
                        assert!(read.metadata.is_empty(), "{name}");
                        return;
                    }
                    assert_eq!(read, whole, "{name}: half a task");
                }
            };
            let delete = async {
                tokio::time::sleep(Duration::from_micros(500 * (n % 10))).await;
                store.delete_task(&id).await.unwrap().unwrap()
            };
            let ((), deleted) = tokio::join!(reads, delete);
            assert!(deleted.deleted_now, "{name}");
            assert!(other.results(&id).await.unwrap().is_empty(), "{name}");
            assert!(other.task_input(&id).await.unwrap().is_none(), "{name}");
        }
    })
    .await;
}
