//! Tasks, their inputs and request ids.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use apollo_domain::place::Place;
use apollo_domain::task::{Input, MediaKind, RunProfile, Task, TaskKind, Url, WorkClass};
use apollo_domain::{TaskError, TaskState};
use apollo_storage::backends::SurrealStorage;
use apollo_storage::dto::{CancelAsked, RequestMatch, TaskInput};
use apollo_storage::store::Storage;
use apollo_storage::testing::{StorageTestExt, SurrealScratch};
use apollo_storage::{Fence, Lease, StorageError, TaskCursor, TaskQuery};

use super::line::set;
use super::{Backend, Raw, on_every_backend};

fn task(id: &str, owner: Option<&str>, request_id: Option<&str>) -> Task {
    let mut task = Task::new(
        id,
        TaskKind::Classify,
        "rev-1",
        RunProfile::Normal,
        owner.map(str::to_string),
    );
    task.request_id = request_id.map(str::to_string);
    task.request_hash = request_id.map(|r| format!("hash-of-{r}"));
    task
}

fn url(main: &str) -> Url {
    Url {
        main: main.into(),
        fallback: None,
    }
}

fn text_input() -> TaskInput {
    TaskInput::new(Input::Text("some text".into()))
}

fn query() -> TaskQuery {
    TaskQuery {
        owner: None,
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 100,
        after: None,
    }
}

fn lease(token: &str) -> Lease<'_> {
    Lease {
        token,
        node: "node-a",
        process: "p1",
        ttl: Duration::from_secs(60),
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// How many `tasks` and `task_inputs` rows the backend holds for `id`.
async fn rows(backend: &Backend, id: &str) -> (i64, i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let count = async |sql: &str| -> i64 {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
                    .bind(id)
                    .fetch_one(pool)
                    .await
                    .unwrap()
            };
            (
                count("SELECT COUNT(*) FROM tasks WHERE id = ?").await,
                count("SELECT COUNT(*) FROM task_inputs WHERE task_id = ?").await,
            )
        }
        Raw::Surreal { client, .. } => {
            let mut resp = client
                .query("RETURN count(SELECT * FROM tasks WHERE key = $id)")
                .query("RETURN count(SELECT * FROM task_inputs WHERE task_id = $id)")
                .bind(("id", id.to_string()))
                .await
                .unwrap();
            (
                resp.take::<Option<i64>>(0).unwrap().unwrap(),
                resp.take::<Option<i64>>(1).unwrap().unwrap(),
            )
        }
    }
}

/// Plants a state (and `created_at`, when given) under the store, as another
/// writer would.
async fn plant(backend: &Backend, id: &str, state: TaskState, created_at: Option<i64>) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query(
                "UPDATE tasks SET state = ?, created_at = COALESCE(?, created_at) WHERE id = ?",
            )
            .bind(state.as_str())
            .bind(created_at)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query(
                    "UPDATE type::record('tasks', $id) SET state = $state,
                         created_at = IF $created_at = NONE THEN created_at ELSE $created_at END",
                )
                .bind(("id", id.to_string()))
                .bind(("state", state.as_str().to_string()))
                .bind(("created_at", created_at))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// Replaces a JSON column of the task `id`'s row in `table`, which names the
/// task in `id_column` on SQLite.
pub(crate) async fn plant_json(
    backend: &Backend, table: &str, id_column: &str, id: &str, column: &str, json: &str,
) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let planted = sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET {column} = ? WHERE {id_column} = ?"
            )))
            .bind(json)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(planted.rows_affected(), 1);
        }
        Raw::Surreal { client, .. } => {
            let planted: Vec<String> = client
                .query(format!(
                    "UPDATE type::record('{table}', $id) SET {column} = $json
                     RETURN VALUE {column}"
                ))
                .bind(("id", id.to_string()))
                .bind(("json", json.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            assert_eq!(planted, [json]);
        }
    }
}

/// Asserts that nothing `error` prints, nor any error behind it, holds
/// `marker`.
pub(crate) fn assert_hides(error: &StorageError, marker: &str) {
    let mut next: Option<&dyn std::error::Error> = Some(error);
    while let Some(error) = next {
        for shown in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            assert!(!shown.contains(marker), "{shown}");
        }
        next = error.source();
    }
}

/// The stored `cancel_requested` and `updated_at` of `id`.
async fn cancel_flag(backend: &Backend, id: &str) -> (bool, i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_as("SELECT cancel_requested != 0, updated_at FROM tasks WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => {
            let mut resp = client
                .query(
                    "RETURN (SELECT VALUE cancel_requested FROM ONLY type::record('tasks', $id))",
                )
                .query("RETURN (SELECT VALUE updated_at FROM ONLY type::record('tasks', $id))")
                .bind(("id", id.to_string()))
                .await
                .unwrap();
            (
                resp.take::<Option<bool>>(0).unwrap().unwrap(),
                resp.take::<Option<i64>>(1).unwrap().unwrap(),
            )
        }
    }
}

/// Sets `updated_at` of `id` back, so a write that touches it shows.
async fn age(backend: &Backend, id: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query("UPDATE tasks SET updated_at = 1 WHERE id = ?")
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE type::record('tasks', $id) SET updated_at = 1")
                .bind(("id", id.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// The stored claim, holder, pin and whether the lease ends in the future.
async fn stored_lease(
    backend: &Backend, id: &str,
) -> (Option<String>, Option<String>, Option<String>, bool) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_as(
            "SELECT claim, claimed_by, pin,
                    COALESCE(lease_until > CAST(unixepoch('subsec') * 1000 AS INTEGER), 0)
             FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => {
            let mut resp = client
                .query(
                    "LET $t = (SELECT * FROM ONLY type::record('tasks', $id));
                     RETURN [$t.claim, $t.claimed_by, $t.pin,
                             $t.lease_until != NONE AND $t.lease_until > time::now()]",
                )
                .bind(("id", id.to_string()))
                .await
                .unwrap();
            let parts: Vec<surrealdb::types::Value> = resp.take(1).unwrap();
            let text = |v: &surrealdb::types::Value| -> Option<String> {
                v.clone().into_t::<Option<String>>().unwrap()
            };
            (
                text(&parts[0]),
                text(&parts[1]),
                text(&parts[2]),
                parts[3].clone().into_t::<bool>().unwrap(),
            )
        }
    }
}

#[tokio::test]
async fn a_created_task_and_its_input_read_back_whole() {
    on_every_backend(|backend| async move {
        let mut stored = task("t1", Some("alice"), Some("r1"));
        stored.profile = RunProfile::Calibration;
        stored.revision = "plan-hash".into();
        stored.metadata = BTreeMap::from([
            ("customer".to_string(), "42".to_string()),
            ("empty".to_string(), String::new()),
        ]);
        stored.threshold_version = Some(7);
        stored.attempts = 2;
        stored.error = Some(TaskError::custom("an earlier failure"));
        let input = TaskInput {
            input: Input::Image(Url {
                main: "https://example.com/a.jpg".into(),
                fallback: Some("https://backup.example.com/a.jpg".into()),
            })
            .into(),
            passthrough: BTreeMap::from([("trace".to_string(), "x-1".to_string())]),
        };
        let before = now_secs();
        backend
            .store
            .create_task(&stored, &input, None, None, None)
            .await
            .unwrap();
        let read = backend.store.get_task("t1").await.unwrap().unwrap();
        assert!(read.created_at >= before, "{}", backend.name);
        assert_eq!(read.updated_at, read.created_at, "{}", backend.name);
        assert_eq!(read.finished_at, None, "{}", backend.name);
        let expected = Task {
            created_at: read.created_at,
            updated_at: read.updated_at,
            ..stored
        };
        assert_eq!(read, expected, "{}", backend.name);
        assert_eq!(
            backend.store.task_input("t1").await.unwrap(),
            Some(input),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn every_input_kind_and_an_empty_task_read_back() {
    on_every_backend(|backend| async move {
        let inputs = [
            Input::Text(String::new()),
            Input::Video(url("https://example.com/v.mp4")),
            Input::Audio(url("https://example.com/a.ogg")),
            Input::Bytes {
                path: PathBuf::from("uploads/abc"),
                kind: MediaKind::Image,
            },
        ];
        for (i, input) in inputs.into_iter().enumerate() {
            let id = format!("t{i}");
            let stored = task(&id, None, None);
            let input = TaskInput::new(input);
            backend
                .store
                .create_plain(&stored, input.input.clone(), None)
                .await;
            let read = backend.store.get_task(&id).await.unwrap().unwrap();
            assert_eq!(read.owner, None, "{}", backend.name);
            assert_eq!(read.request_id, None, "{}", backend.name);
            assert_eq!(read.request_hash, None, "{}", backend.name);
            assert_eq!(read.class, WorkClass::Interactive, "{}", backend.name);
            assert_eq!(read.judge, None, "{}", backend.name);
            assert!(read.deadline_at.is_some(), "{}", backend.name);
            assert_eq!(read.judgement, None, "{}", backend.name);
            assert!(read.metadata.is_empty(), "{}", backend.name);
            assert_eq!(read.threshold_version, None, "{}", backend.name);
            assert_eq!(read.error, None, "{}", backend.name);
            assert_eq!(read.state, TaskState::Queued, "{}", backend.name);
            assert_eq!(
                backend.store.task_input(&id).await.unwrap(),
                Some(input),
                "{}",
                backend.name
            );
        }
    })
    .await;
}

#[tokio::test]
async fn stored_task_json_that_cant_be_read_is_named_without_its_text() {
    const MARKER: &str = "secret words";
    on_every_backend(|backend| async move {
        let store = &backend.store;
        let mut stored = task("t1", None, None);
        stored.metadata = BTreeMap::from([("k".into(), "v".into())]);
        let mut input = text_input();
        input.passthrough = BTreeMap::from([("k".into(), "v".into())]);
        store
            .create_task(&stored, &input, None, None, None)
            .await
            .unwrap();

        // Per column: wrong types, which serde quotes, and broken syntax.
        let inputs = [
            format!(r#""{MARKER}""#),
            format!(r#"{{"Url":"{MARKER}"}}"#),
            format!(r#"{{"Text":"{MARKER}"#),
        ];
        let maps = [
            format!(r#""{MARKER}""#),
            format!(r#"{{"{MARKER}":1}}"#),
            format!(r#"{{"k":"{MARKER}""#),
        ];
        // The input goes last: it is read before the passthrough.
        for json in &maps {
            plant_json(
                &backend, "task_inputs", "task_id", "t1", "passthrough_json", json,
            )
            .await;
            let error = store.task_input("t1").await.unwrap_err();
            assert_eq!(
                error.to_string(),
                "corrupt stored data: task `t1`: its stored passthrough can't be read",
                "{}: {json}",
                backend.name
            );
            assert_hides(&error, MARKER);
        }
        for json in &inputs {
            plant_json(&backend, "task_inputs", "task_id", "t1", "spec_json", json).await;
            let error = store.task_input("t1").await.unwrap_err();
            assert_eq!(
                error.to_string(),
                "corrupt stored data: task `t1`: its stored input can't be read",
                "{}: {json}",
                backend.name
            );
            assert_hides(&error, MARKER);
        }
        for json in &maps {
            plant_json(&backend, "tasks", "id", "t1", "metadata_json", json).await;
            for error in [
                store.get_task("t1").await.unwrap_err(),
                store.list_tasks(&query()).await.unwrap_err(),
            ] {
                assert_eq!(
                    error.to_string(),
                    "corrupt stored data: task `t1`: its stored metadata can't be read",
                    "{}: {json}",
                    backend.name
                );
                assert_hides(&error, MARKER);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn an_unknown_task_has_no_task_and_no_input() {
    on_every_backend(|backend| async move {
        assert_eq!(backend.store.get_task("nope").await.unwrap(), None);
        assert_eq!(backend.store.task_input("nope").await.unwrap(), None);
        assert_eq!(
            backend.store.task_by_request(None, "nope").await.unwrap(),
            None
        );
    })
    .await;
}

#[tokio::test]
async fn a_task_created_terminal_is_finished_at_creation() {
    on_every_backend(|backend| async move {
        let mut stored = task("t1", None, None);
        stored.state = TaskState::Failed;
        backend
            .store
            .create_plain(&stored, text_input().input, None)
            .await;
        let read = backend.store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(read.state, TaskState::Failed, "{}", backend.name);
        assert_eq!(read.finished_at, Some(read.created_at), "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_create_stamps_its_lease_and_pin_and_without_them_none() {
    on_every_backend(|backend| async move {
        let held = lease("claim-1");
        backend
            .store
            .create_task(
                &task("t1", None, None),
                &text_input(),
                None,
                Some(&held),
                Some("node-a"),
            )
            .await
            .unwrap();
        assert_eq!(
            stored_lease(&backend, "t1").await,
            (
                Some("claim-1".into()),
                Some("node-a/p1".into()),
                Some("node-a".into()),
                true
            ),
            "{}",
            backend.name
        );
        backend
            .store
            .create_plain(&task("t2", None, None), text_input().input, None)
            .await;
        assert_eq!(
            stored_lease(&backend, "t2").await,
            (None, None, None, false),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_create_of_a_stored_id_fails_and_changes_nothing() {
    on_every_backend(|backend| async move {
        let first = task("t1", Some("alice"), Some("r1"));
        backend
            .store
            .create_plain(&first, text_input().input, None)
            .await;
        let before = backend.store.get_task("t1").await.unwrap();
        // Another request id, so only the id is taken.
        let mut second = task("t1", Some("bob"), Some("r2"));
        second.revision = "other".into();
        let error = backend
            .store
            .create_task(
                &second,
                &TaskInput::new(Input::Text("other".into())),
                None,
                Some(&lease("c")),
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&error, StorageError::TaskExists(id) if id == "t1"),
            "{}: {error}",
            backend.name
        );
        assert_eq!(backend.store.get_task("t1").await.unwrap(), before);
        assert_eq!(
            backend.store.task_input("t1").await.unwrap(),
            Some(text_input()),
            "{}",
            backend.name
        );
        assert_eq!(
            backend
                .store
                .task_by_request(Some("bob"), "r2")
                .await
                .unwrap(),
            None,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_request_id_is_taken_once_per_owner_also_without_an_owner() {
    on_every_backend(|backend| async move {
        let create = async |id: &str, owner: Option<&str>, request_id: Option<&str>| {
            backend
                .store
                .create_task(
                    &task(id, owner, request_id),
                    &text_input(),
                    None,
                    None,
                    None,
                )
                .await
        };
        create("a1", Some("alice"), Some("r1")).await.unwrap();
        create("b1", Some("bob"), Some("r1")).await.unwrap();
        create("n1", None, Some("r1")).await.unwrap();
        create("a2", Some("alice"), None).await.unwrap();
        create("a3", Some("alice"), None).await.unwrap();
        create("n2", None, None).await.unwrap();
        create("n3", None, None).await.unwrap();
        for (id, owner) in [("a4", Some("alice")), ("n4", None)] {
            let error = create(id, owner, Some("r1")).await.unwrap_err();
            assert!(
                matches!(&error, StorageError::RequestExists(r) if r == "r1"),
                "{} {id}: {error}",
                backend.name
            );
            assert_eq!(rows(&backend, id).await, (0, 0), "{} {id}", backend.name);
        }
        assert!(
            StorageError::RequestExists("r1".into())
                .to_string()
                .contains("`r1`")
        );
    })
    .await;
}

#[tokio::test]
async fn task_by_request_gives_the_owners_task_and_its_request_hash() {
    on_every_backend(|backend| async move {
        for (id, owner) in [("a1", Some("alice")), ("b1", Some("bob")), ("n1", None)] {
            let mut stored = task(id, owner, Some("r1"));
            stored.request_hash = Some(format!("hash-{id}"));
            backend
                .store
                .create_plain(&stored, text_input().input, None)
                .await;
        }
        let mut no_hash = task("a2", Some("alice"), Some("r2"));
        no_hash.request_hash = None;
        backend
            .store
            .create_plain(&no_hash, text_input().input, None)
            .await;
        let found = async |owner: Option<&str>, request_id: &str| {
            backend
                .store
                .task_by_request(owner, request_id)
                .await
                .unwrap()
        };
        let matched = |id: &str, hash: Option<&str>| {
            Some(RequestMatch {
                task_id: id.to_string(),
                kind: TaskKind::Classify,
                deleted: false,
                request_hash: hash.map(str::to_string),
                secret_id: None,
            })
        };
        assert_eq!(
            found(Some("alice"), "r1").await,
            matched("a1", Some("hash-a1"))
        );
        assert_eq!(
            found(Some("bob"), "r1").await,
            matched("b1", Some("hash-b1"))
        );
        assert_eq!(found(None, "r1").await, matched("n1", Some("hash-n1")));
        assert_eq!(found(Some("alice"), "r2").await, matched("a2", None));
        assert_eq!(found(Some("carol"), "r1").await, None, "{}", backend.name);
        assert_eq!(found(None, "r2").await, None, "{}", backend.name);
        assert_eq!(found(Some("alice"), "r3").await, None, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_tombstone_keeps_its_request_id_taken() {
    on_every_backend(|backend| async move {
        backend
            .store
            .create_plain(&task("t1", None, Some("r1")), text_input().input, None)
            .await;
        plant(&backend, "t1", TaskState::Deleted, None).await;
        let error = backend
            .store
            .create_task(
                &task("t2", None, Some("r1")),
                &text_input(),
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, StorageError::RequestExists(_)),
            "{}: {error}",
            backend.name
        );
        let found = backend.store.task_by_request(None, "r1").await.unwrap();
        assert_eq!(found.map(|m| m.task_id).as_deref(), Some("t1"));
    })
    .await;
}

/// Runs one create of `owner`'s `request_id` per store at once, each with
/// its own id, and asserts that exactly one succeeded and the others were
/// told the request id is taken, leaving no row.
async fn create_concurrently(
    backend: &Backend, stores: Vec<Arc<dyn Storage>>, round: usize, owner: Option<&str>,
) {
    let request_id = format!("r{round}");
    let creates = stores.into_iter().enumerate().map(|(i, store)| {
        let stored = task(&format!("t{round}-{i}"), owner, Some(&request_id));
        tokio::spawn(async move {
            store
                .create_task(&stored, &text_input(), None, None, None)
                .await
                .map(|()| stored.id)
        })
    });
    let results: Vec<_> = futures::future::join_all(creates)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let created: Vec<&String> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert_eq!(created.len(), 1, "{} {results:?}", backend.name);
    for (i, result) in results.iter().enumerate() {
        match result {
            Ok(_) => {}
            Err(StorageError::RequestExists(r)) if *r == request_id => {
                let id = format!("t{round}-{i}");
                assert_eq!(rows(backend, &id).await, (0, 0), "{} {id}", backend.name);
            }
            Err(e) => panic!("{}: create {i} failed: {e}", backend.name),
        }
    }
    let found = backend
        .store
        .task_by_request(owner, &request_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&found.task_id, created[0], "{}", backend.name);
    assert_eq!(rows(backend, created[0]).await, (1, 1), "{}", backend.name);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creates_of_one_request_id_store_exactly_one_task() {
    on_every_backend(|backend| async move {
        for round in 0..6 {
            let owner = if round % 2 == 0 { Some("alice") } else { None };
            let stores = (0..8).map(|_| backend.store.clone()).collect();
            create_concurrently(&backend, stores, round, owner).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surreal_instances_creating_one_request_id_together_store_exactly_one_task() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let backend = Backend::surreal(&scratch);
            let mut stores: Vec<Arc<dyn Storage>> = Vec::new();
            for _ in 0..8 {
                stores.push(Arc::new(
                    SurrealStorage::connect(&scratch.config()).await.unwrap(),
                ));
            }
            for round in 0..6 {
                let owner = if round % 2 == 0 { Some("alice") } else { None };
                create_concurrently(&backend, stores.clone(), round, owner).await;
            }
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creates_of_one_id_store_it_once() {
    on_every_backend(|backend| async move {
        let creates = (0..8).map(|i| {
            let store = backend.store.clone();
            let stored = task("t1", None, Some(&format!("r{i}")));
            tokio::spawn(async move {
                store
                    .create_task(&stored, &text_input(), None, None, None)
                    .await
            })
        });
        let results: Vec<_> = futures::future::join_all(creates)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{} {results:?}",
            backend.name
        );
        for result in &results {
            if let Err(e) = result {
                assert!(
                    matches!(e, StorageError::TaskExists(_)),
                    "{}: {e}",
                    backend.name
                );
            }
        }
        assert_eq!(rows(&backend, "t1").await, (1, 1), "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_create_whose_input_write_fails_leaves_no_row_and_its_request_id_free() {
    on_every_backend(|backend| async move {
        // Makes the second write of the create fail.
        match &backend.raw {
            Raw::Sqlite { pool, .. } => {
                sqlx::query(
                    "CREATE TRIGGER refuse_inputs BEFORE INSERT ON task_inputs
                     BEGIN SELECT RAISE(ABORT, 'forced'); END",
                )
                .execute(pool)
                .await
                .unwrap();
            }
            Raw::Surreal { client, .. } => {
                client
                    .query("CREATE task_inputs:t1 SET planted = true")
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
            }
        }
        let stored = task("t1", Some("alice"), Some("r1"));
        let error = backend
            .store
            .create_task(&stored, &text_input(), None, Some(&lease("c")), None)
            .await
            .unwrap_err();
        assert!(
            !matches!(
                error,
                StorageError::TaskExists(_) | StorageError::RequestExists(_)
            ),
            "{}: {error}",
            backend.name
        );
        assert_eq!(backend.store.get_task("t1").await.unwrap(), None);
        assert_eq!(
            backend
                .store
                .task_by_request(Some("alice"), "r1")
                .await
                .unwrap(),
            None,
            "{}",
            backend.name
        );
        match &backend.raw {
            Raw::Sqlite { pool, .. } => {
                sqlx::query("DROP TRIGGER refuse_inputs")
                    .execute(pool)
                    .await
                    .unwrap();
            }
            Raw::Surreal { client, .. } => {
                client
                    .query("DELETE task_inputs:t1")
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
            }
        }
        // The same request id, under another id: nothing holds it.
        let again = task("t2", Some("alice"), Some("r1"));
        backend
            .store
            .create_plain(&again, text_input().input, None)
            .await;
        assert_eq!(rows(&backend, "t1").await, (0, 0), "{}", backend.name);
        assert_eq!(rows(&backend, "t2").await, (1, 1), "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn list_tasks_pages_newest_first_and_leaves_tombstones_out() {
    on_every_backend(|backend| async move {
        // t1..t5 at 100..500; t3 and t4 share a second, so the id decides.
        for (id, at) in [
            ("t1", 100),
            ("t2", 200),
            ("t3", 300),
            ("t4", 300),
            ("t5", 500),
        ] {
            backend
                .store
                .create_plain(&task(id, None, None), text_input().input, None)
                .await;
            plant(&backend, id, TaskState::Queued, Some(at)).await;
        }
        plant(&backend, "t2", TaskState::Deleted, None).await;
        let ids = |tasks: &[Task]| tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>();

        let page = backend.store.list_tasks(&query()).await.unwrap();
        assert_eq!(
            ids(&page.tasks),
            ["t5", "t4", "t3", "t1"],
            "{}",
            backend.name
        );
        assert_eq!(page.next, None, "{}", backend.name);
        assert!(page.tasks.iter().all(|t| t.results.is_empty()));

        let mut paged = Vec::new();
        let mut after = None;
        loop {
            let page = backend
                .store
                .list_tasks(&TaskQuery {
                    limit: 2,
                    after: after.clone(),
                    ..query()
                })
                .await
                .unwrap();
            paged.extend(ids(&page.tasks));
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!(paged, ["t5", "t4", "t3", "t1"], "{}", backend.name);

        let first = backend
            .store
            .list_tasks(&TaskQuery {
                limit: 2,
                ..query()
            })
            .await
            .unwrap();
        assert_eq!(
            first.next,
            Some(TaskCursor {
                created_at: 300,
                id: "t4".into()
            }),
            "{}",
            backend.name
        );

        let deleted = backend
            .store
            .list_tasks(&TaskQuery {
                states: vec![TaskState::Deleted],
                ..query()
            })
            .await
            .unwrap();
        assert_eq!(ids(&deleted.tasks), ["t2"], "{}", backend.name);

        let window = backend
            .store
            .list_tasks(&TaskQuery {
                created_after: Some(300),
                created_before: Some(500),
                ..query()
            })
            .await
            .unwrap();
        assert_eq!(ids(&window.tasks), ["t4", "t3"], "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn list_tasks_filters_by_owner_and_state() {
    on_every_backend(|backend| async move {
        for (id, owner) in [
            ("a1", Some("alice")),
            ("a2", Some("alice")),
            ("b1", Some("bob")),
        ] {
            backend
                .store
                .create_plain(&task(id, owner, None), text_input().input, None)
                .await;
        }
        backend
            .store
            .create_plain(&task("n1", None, None), text_input().input, None)
            .await;
        plant(&backend, "a2", TaskState::Completed, None).await;
        let ids = async |query: TaskQuery| {
            let mut ids: Vec<String> = backend
                .store
                .list_tasks(&query)
                .await
                .unwrap()
                .tasks
                .into_iter()
                .map(|t| t.id)
                .collect();
            ids.sort();
            ids
        };
        let alice = Some(Some("alice".to_string()));
        assert_eq!(
            ids(TaskQuery {
                owner: alice.clone(),
                ..query()
            })
            .await,
            ["a1", "a2"]
        );
        assert_eq!(
            ids(TaskQuery {
                owner: Some(None),
                ..query()
            })
            .await,
            ["n1"],
            "{}",
            backend.name
        );
        assert_eq!(
            ids(TaskQuery {
                owner: alice,
                states: vec![TaskState::Completed],
                ..query()
            })
            .await,
            ["a2"]
        );
        assert_eq!(
            ids(TaskQuery {
                states: vec![TaskState::Queued, TaskState::Processing],
                ..query()
            })
            .await,
            ["a1", "b1", "n1"]
        );
    })
    .await;
}

#[tokio::test]
async fn count_tasks_by_state_counts_each_state_and_leaves_empty_ones_out() {
    on_every_backend(|backend| async move {
        assert!(
            backend
                .store
                .count_tasks_by_state()
                .await
                .unwrap()
                .is_empty()
        );
        for id in ["t1", "t2", "t3", "t4"] {
            backend
                .store
                .create_plain(&task(id, None, None), text_input().input, None)
                .await;
        }
        plant(&backend, "t3", TaskState::Completed, None).await;
        plant(&backend, "t4", TaskState::Deleted, None).await;
        let mut counts = backend.store.count_tasks_by_state().await.unwrap();
        counts.sort_by_key(|(state, _)| state.as_str());
        assert_eq!(
            counts,
            [
                (TaskState::Completed, 1),
                (TaskState::Deleted, 1),
                (TaskState::Queued, 2)
            ],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn set_task_state_moves_an_unfinished_task_under_its_claim() {
    on_every_backend(|backend| async move {
        backend
            .store
            .create_plain(
                &task("t1", None, None),
                text_input().input,
                Some(&lease("c1")),
            )
            .await;
        let set = async |state: TaskState, fence: Fence<'_>| {
            backend.store.set_task_state("t1", state, fence).await
        };
        let state = async || backend.store.get_task("t1").await.unwrap().unwrap().state;

        assert!(
            set(TaskState::Processing, Fence::Claim("c1"))
                .await
                .unwrap()
        );
        assert_eq!(state().await, TaskState::Processing, "{}", backend.name);
        // Another claim's write lands nowhere.
        assert!(!set(TaskState::Queued, Fence::Claim("c2")).await.unwrap());
        assert_eq!(state().await, TaskState::Processing, "{}", backend.name);
        assert!(set(TaskState::Queued, Fence::Unchecked).await.unwrap());
        assert_eq!(state().await, TaskState::Queued, "{}", backend.name);
        let read = backend.store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(read.finished_at, None, "{}", backend.name);

        for terminal in [
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Deleted,
        ] {
            let error = set(terminal, Fence::Unchecked).await.unwrap_err();
            assert!(
                matches!(&error, StorageError::Invalid(m) if m.contains(terminal.as_str())),
                "{}: {error}",
                backend.name
            );
        }
        assert_eq!(state().await, TaskState::Queued, "{}", backend.name);

        assert!(
            !backend
                .store
                .set_task_state("nope", TaskState::Processing, Fence::Unchecked)
                .await
                .unwrap()
        );
    })
    .await;
}

#[tokio::test]
async fn set_task_state_never_moves_a_finished_task() {
    on_every_backend(|backend| async move {
        for (id, finished) in [
            ("t1", TaskState::Completed),
            ("t2", TaskState::Failed),
            ("t3", TaskState::Cancelled),
            ("t4", TaskState::Deleted),
        ] {
            backend
                .store
                .create_plain(&task(id, None, None), text_input().input, Some(&lease("c")))
                .await;
            plant(&backend, id, finished, None).await;
            for fence in [Fence::Claim("c"), Fence::Unchecked] {
                assert!(
                    !backend
                        .store
                        .set_task_state(id, TaskState::Processing, fence)
                        .await
                        .unwrap(),
                    "{} {id}",
                    backend.name
                );
            }
            let read = backend.store.get_task(id).await.unwrap().unwrap();
            assert_eq!(read.state, finished, "{} {id}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn a_cancel_request_marks_an_unfinished_task_and_can_be_repeated() {
    on_every_backend(|backend| async move {
        for (id, state) in [("t1", TaskState::Queued), ("t2", TaskState::Processing)] {
            backend
                .store
                .create_plain(&task(id, None, None), text_input().input, None)
                .await;
            plant(&backend, id, state, None).await;
            age(&backend, id).await;
            assert!(backend.store.request_cancel(id).await.unwrap().is_stored());
            let (requested, updated_at) = cancel_flag(&backend, id).await;
            assert!(requested, "{} {id}", backend.name);
            assert!(updated_at > 1, "{} {id}", backend.name);
            assert!(backend.store.request_cancel(id).await.unwrap().is_stored());
            // The state is the run's to finish.
            let read = backend.store.get_task(id).await.unwrap().unwrap();
            assert_eq!(read.state, state, "{} {id}", backend.name);
        }
        assert!(
            !backend
                .store
                .request_cancel("nope")
                .await
                .unwrap()
                .is_stored()
        );
    })
    .await;
}

#[tokio::test]
async fn a_cancel_request_says_whether_the_task_waits_is_held_or_is_over() {
    on_every_backend(|backend| async move {
        let (store, name) = (&backend.store, backend.name);
        for id in ["waits", "held", "over", "odd"] {
            let task = task(id, None, None);
            store.create_plain(&task, text_input().input, None).await;
        }
        store.hold_plain("held", Fence::Unchecked).await;
        plant(&backend, "over", TaskState::Completed, None).await;

        // The task that waits, as the clean-up's look shows it.
        let asked = store.request_cancel("waits").await.unwrap();
        let found = store.cancelled_waiting(None, 9).await.unwrap().tasks;
        assert_eq!(found.len(), 1, "{name}");
        assert_eq!(asked, CancelAsked::Waits(found[0].clone()), "{name}");
        let again = store.request_cancel("waits").await.unwrap();
        assert_eq!(again, asked, "{name}");
        let held = store.request_cancel("held").await.unwrap();
        assert_eq!(held, CancelAsked::Held, "{name}");
        for id in ["over", "nope"] {
            let over = store.request_cancel(id).await.unwrap();
            assert_eq!(over, CancelAsked::Over, "{name} {id}");
        }

        // The cancel of one that can't be read is stored all the same.
        set(&backend, "odd", "class = 'dance'", "class = 'dance'").await;
        assert!(store.request_cancel("odd").await.is_err(), "{name}");
        assert!(cancel_flag(&backend, "odd").await.0, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_cancel_request_never_touches_a_finished_task() {
    on_every_backend(|backend| async move {
        for (id, finished) in [
            ("t1", TaskState::Completed),
            ("t2", TaskState::Failed),
            ("t3", TaskState::Cancelled),
            ("t4", TaskState::Deleted),
        ] {
            backend
                .store
                .create_plain(&task(id, None, None), text_input().input, None)
                .await;
            plant(&backend, id, finished, None).await;
            age(&backend, id).await;
            assert!(
                !backend.store.request_cancel(id).await.unwrap().is_stored(),
                "{} {id}",
                backend.name
            );
            assert_eq!(
                cancel_flag(&backend, id).await,
                (false, 1),
                "{} {id}",
                backend.name
            );
            let read = backend.store.get_task(id).await.unwrap().unwrap();
            assert_eq!(read.state, finished, "{} {id}", backend.name);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_racing_a_finish_never_overwrites_it() {
    on_every_backend(|backend| async move {
        for round in 0..8 {
            let id = format!("t{round}");
            backend
                .store
                .create_plain(&task(&id, None, None), text_input().input, None)
                .await;
            let store = backend.store.clone();
            let cancel_id = id.clone();
            let cancel = tokio::spawn(async move { store.request_cancel(&cancel_id).await });
            plant(&backend, &id, TaskState::Completed, None).await;
            let marked = cancel.await.unwrap().unwrap().is_stored();
            let read = backend.store.get_task(&id).await.unwrap().unwrap();
            assert_eq!(read.state, TaskState::Completed, "{} {id}", backend.name);
            // Marked only if it landed before the finish.
            let (requested, _) = cancel_flag(&backend, &id).await;
            assert!(!requested || marked, "{} {id}", backend.name);
        }
    })
    .await;
}

/// Of the task `id`: `place`, whether it has a position within a minute of the
/// database's now, `started`, `progressed`, and whether `run_on` is set.
async fn line_columns(backend: &Backend, id: &str) -> (String, bool, bool, bool, bool) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_as(
            "SELECT place,
                    COALESCE(abs(queued_at - unixepoch('subsec') * 1000) < 60000, 0),
                    started, progressed, run_on IS NOT NULL
             FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => {
            let mut resp = client
                .query(
                    "LET $t = type::record('tasks', $id);
                     RETURN $t.place;
                     RETURN [$t.queued_at != NONE AND time::now() - $t.queued_at < 1m,
                             $t.started, $t.progressed, $t.run_on != NONE]",
                )
                .bind(("id", id.to_string()))
                .await
                .unwrap();
            let place: Option<String> = resp.take(1).unwrap();
            let flags: Vec<bool> = resp.take(2).unwrap();
            (place.unwrap(), flags[0], flags[1], flags[2], flags[3])
        }
    }
}

#[tokio::test]
async fn a_new_task_has_its_place_and_a_position_in_the_line() {
    on_every_backend(|backend| async move {
        for place in ["any", "main", "prefer:gpu", "only:gpu-1"] {
            let task = Task {
                place: place.parse().unwrap(),
                ..task(place, None, None)
            };
            backend
                .store
                .create_plain(&task, Input::Text("t".into()), None)
                .await;
            assert_eq!(
                line_columns(&backend, place).await,
                (place.to_string(), true, false, false, false),
                "{}",
                backend.name
            );
            let read = backend.store.get_task(place).await.unwrap().unwrap();
            assert_eq!(read.place, task.place, "{}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn a_stored_place_that_is_none_is_corrupt_data_that_names_it() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        store
            .create_plain(&task("t1", None, None), Input::Text("t".into()), None)
            .await;
        backend
            .execute(
                "UPDATE tasks SET place = 'only:main' WHERE id = 't1'",
                "UPDATE tasks:t1 SET place = 'only:main'",
            )
            .await;
        let error = store.get_task("t1").await.unwrap_err();
        assert!(
            matches!(&error, StorageError::Corrupt(message) if message.contains("`only:main`")),
            "{}: {error}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_deleted_task_has_the_place_any_and_no_position() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let waiting = Task {
            place: "only:gpu".parse().unwrap(),
            ..task("t1", None, None)
        };
        store
            .create_plain(&waiting, Input::Text("t".into()), None)
            .await;
        backend
            .execute(
                "UPDATE tasks SET progressed = 1, run_on = 'only:gpu' WHERE id = 't1'",
                "UPDATE tasks:t1 SET progressed = true, run_on = 'only:gpu'",
            )
            .await;
        assert!(store.delete_task("t1").await.unwrap().unwrap().deleted_now);
        assert_eq!(
            line_columns(&backend, "t1").await,
            ("any".to_string(), false, false, false, false),
            "{}",
            backend.name
        );
        let tomb = store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(
            (tomb.state, tomb.place),
            (TaskState::Deleted, Place::Any),
            "{}",
            backend.name
        );
    })
    .await;
}
