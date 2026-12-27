//! The new store's scratch databases in `apollo_storage::testing`.

// Test-only crate: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use apollo_domain::TaskState;
use apollo_domain::place::Place;
use apollo_domain::task::{Input, RunProfile, Task, TaskKind};
use apollo_storage::dto::{Freed, TaskInput};
use apollo_storage::store::Storage;
use apollo_storage::testing::{Dump, PlantedLease, SqliteScratch, SurrealScratch};
use apollo_storage::testing::{NAMESPACE, StorageTestExt};
use apollo_storage::{ClaimMode, Delivery, Fence, Finished};

const TTL: Duration = Duration::from_secs(60);
const AGO: Duration = Duration::from_secs(5);

fn lease(node: &str) -> PlantedLease<'_> {
    PlantedLease {
        token: node,
        node,
        process: "p1",
        ttl: TTL,
    }
}

/// Creates the task `id`, claimed by node `n1`.
async fn claimed_task(store: &dyn Storage, id: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    let input = Input::Text("t".into());
    store.create_plain(&task, input, Some(&lease("n1"))).await;
}

/// Node `n2` frees the claim of `n1` on `id`, if it lapsed, and takes the task.
async fn take_over(store: &dyn Storage, id: &str) -> Option<u32> {
    let lapsed = Freed::lapsed(Place::Any);
    // `NotHeld` while the claim runs on; then there is nothing to take.
    let _ = store.free(id, "n1", &lapsed).await.unwrap();
    let claim = store.take_plain(id, &lease("n2")).await;
    claim.map(|claim| claim.attempts)
}

/// Creates the task `id` and finishes it, its event claimed by `n1/p1`.
async fn finished_task(store: &dyn Storage, id: &str) {
    claimed_task(store, id).await;
    let delivery = Delivery::Claim {
        holder: "n1/p1",
        target: "t://x",
        ttl: TTL,
    };
    let finished = store
        .finish_plain(
            id,
            TaskState::Completed,
            Some(0),
            Fence::Unchecked,
            delivery,
        )
        .await;
    assert_eq!(finished, Finished::Written);
}

/// Creates and finishes a task with [`StorageTestExt`] and reads it back.
async fn exercise_plain_create_and_finish(store: &dyn Storage) {
    let task = Task::new("p1", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    let input = Input::Text("plain".into());
    store
        .create_plain(&task, input.clone(), Some(&lease("n1")))
        .await;
    let created = store.get_task("p1").await.unwrap().unwrap();
    assert_eq!(created.state, TaskState::Processing);
    assert_eq!(
        store.task_input("p1").await.unwrap(),
        Some(TaskInput::new(input))
    );

    let finish = async |state, fence| {
        store
            .finish_plain("p1", state, Some(3), fence, Delivery::Off)
            .await
    };
    assert_eq!(
        finish(TaskState::Completed, Fence::Claim("n2")).await,
        Finished::NotHeld
    );
    assert_eq!(
        finish(TaskState::Completed, Fence::Claim("n1")).await,
        Finished::Written
    );
    assert_eq!(
        finish(TaskState::Cancelled, Fence::Unchecked).await,
        Finished::NotHeld
    );
    let finished = store.get_task("p1").await.unwrap().unwrap();
    assert_eq!(finished.state, TaskState::Completed);
    assert_eq!(finished.threshold_version, Some(3));
    assert_eq!(finished.error, None);
}

/// The task ids `n2/p1` claims for delivery, taking only lapsed claims.
async fn claim_events(store: &dyn Storage) -> Vec<String> {
    store
        .claim_pending_events("n2/p1", Some("t://x"), ClaimMode::Expired, TTL, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.task_id)
        .collect()
}

async fn surreal_databases(client: &Surreal<Any>) -> Vec<String> {
    client
        .query("RETURN object::keys((INFO FOR NS).databases)")
        .await
        .unwrap()
        .take::<Vec<String>>(0)
        .unwrap()
}

#[tokio::test]
async fn a_sqlite_scratch_is_migrated_and_its_pool_sees_the_schema() {
    let scratch = SqliteScratch::create().await;
    let tables = Dump::sqlite_tables(scratch.pool()).await;
    assert!(tables.contains("tasks"), "{tables:?}");
    scratch.store().migrate().await.unwrap();
    assert_eq!(Dump::sqlite_tables(scratch.pool()).await, tables);
}

#[tokio::test]
async fn an_empty_sqlite_scratch_has_no_tables_until_its_store_migrates() {
    let scratch = SqliteScratch::create_empty().await;
    assert!(Dump::sqlite_tables(scratch.pool()).await.is_empty());
    scratch.store().migrate().await.unwrap();
    assert!(Dump::sqlite_tables(scratch.pool()).await.contains("tasks"));
}

#[tokio::test]
async fn the_sqlite_pool_reads_back_the_rows_it_plants() {
    let scratch = SqliteScratch::create().await;
    sqlx::query(
        "INSERT INTO tasks (id, kind, state, revision, profile, created_at, updated_at)
         VALUES ('t1', 'classify', 'queued', 'r', 'normal', 0, 0)",
    )
    .execute(scratch.pool())
    .await
    .unwrap();
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM tasks")
        .fetch_all(scratch.pool())
        .await
        .unwrap();
    assert_eq!(ids, ["t1"]);
}

#[tokio::test]
async fn a_sqlite_scratch_sets_a_blocklist_header() {
    let scratch = SqliteScratch::create().await;
    sqlx::query(
        "INSERT INTO pdq_list (list, version, epoch, count, created_at)
         VALUES ('l', 1, 'e1', 0, 0)",
    )
    .execute(scratch.pool())
    .await
    .unwrap();
    scratch.set_blocklist_header("l", 7, "e2").await;
    let header: (i64, String) =
        sqlx::query_as("SELECT version, epoch FROM pdq_list WHERE list = 'l'")
            .fetch_one(scratch.pool())
            .await
            .unwrap();
    assert_eq!(header, (7, "e2".to_string()));
}

#[tokio::test]
async fn a_sqlite_scratch_config_names_its_file_and_drop_removes_it() {
    let scratch = SqliteScratch::create().await;
    let path = scratch.path().to_path_buf();
    assert_eq!(scratch.config().path, path.to_string_lossy());
    assert!(path.exists());
    drop(scratch);
    assert!(!path.exists());
}

#[tokio::test]
async fn sqlite_scratches_get_files_of_their_own() {
    let first = SqliteScratch::create().await;
    let second = SqliteScratch::create().await;
    assert_ne!(first.path(), second.path());
}

#[tokio::test]
async fn a_surreal_scratch_is_migrated_in_the_test_namespace() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let config = scratch.config();
            assert_eq!(config.namespace, NAMESPACE);
            let tables = Dump::surreal_tables(scratch.client()).await;
            assert!(tables.contains("tasks"), "{tables:?}");
            scratch.store().migrate().await.unwrap();
            assert_eq!(Dump::surreal_tables(scratch.client()).await, tables);
        })
        .await;
}

#[tokio::test]
async fn an_empty_surreal_scratch_has_no_tables_until_its_store_migrates() {
    let Some(scratch) = SurrealScratch::create_empty().await else {
        return;
    };
    scratch
        .remove_after(async {
            assert!(Dump::surreal_tables(scratch.client()).await.is_empty());
            scratch.store().migrate().await.unwrap();
            assert!(
                Dump::surreal_tables(scratch.client())
                    .await
                    .contains("tasks")
            );
        })
        .await;
}

#[tokio::test]
async fn the_surreal_client_reads_back_the_rows_it_plants() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            scratch
                .client()
                .query("CREATE tasks:t1 SET kind = 'classify', state = 'queued'")
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
            let states: Vec<String> = scratch
                .client()
                .query("SELECT VALUE state FROM tasks")
                .await
                .unwrap()
                .take(0)
                .unwrap();
            assert_eq!(states, ["queued"]);
        })
        .await;
}

#[tokio::test]
async fn a_surreal_scratch_sets_a_blocklist_header() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            scratch
                .client()
                .query("CREATE pdq_list:l SET list = 'l', version = 1, epoch = 'e1', count = 0")
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
            scratch.set_blocklist_header("l", 7, "e2").await;
            let mut response = scratch
                .client()
                .query("RETURN pdq_list:l.version; RETURN pdq_list:l.epoch;")
                .await
                .unwrap();
            let version: Option<i64> = response.take(0).unwrap();
            let epoch: Option<String> = response.take(1).unwrap();
            assert_eq!((version, epoch), (Some(7), Some("e2".to_string())));
        })
        .await;
}

#[tokio::test]
async fn removing_a_surreal_scratch_drops_its_database() {
    let (Some(scratch), Some(witness)) = (
        SurrealScratch::create().await,
        SurrealScratch::create_empty().await,
    ) else {
        return;
    };
    // Read from another database: the removed one can't be queried any more.
    witness
        .remove_after(async {
            let database = scratch.config().database;
            assert!(
                surreal_databases(witness.client())
                    .await
                    .contains(&database)
            );
            scratch.remove().await;
            assert!(
                !surreal_databases(witness.client())
                    .await
                    .contains(&database)
            );
        })
        .await;
}

#[tokio::test]
async fn a_surreal_scratch_is_removed_also_when_its_test_panics() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    let database = scratch.config().database;
    let run = tokio::spawn(async move {
        scratch
            .remove_after(async { panic!("the test failed") })
            .await;
    });
    assert!(run.await.unwrap_err().is_panic());
    let Some(other) = SurrealScratch::create_empty().await else {
        return;
    };
    other
        .remove_after(async {
            assert!(!surreal_databases(other.client()).await.contains(&database));
        })
        .await;
}

#[tokio::test]
async fn surreal_scratches_get_databases_of_their_own() {
    let (Some(first), Some(second)) = (
        SurrealScratch::create().await,
        SurrealScratch::create().await,
    ) else {
        return;
    };
    first
        .remove_after(second.remove_after(async {
            assert_ne!(first.config().database, second.config().database);
        }))
        .await;
}

#[tokio::test]
async fn an_expired_sqlite_lease_lets_another_claimer_take_the_task_over_and_counts_an_attempt() {
    let scratch = SqliteScratch::create().await;
    let store = scratch.store();
    claimed_task(store.as_ref(), "t1").await;
    assert_eq!(scratch.attempts("t1").await, 0);
    assert_eq!(scratch.lease("t1").await, (Some("main:n1/p1".into()), true));
    assert_eq!(take_over(store.as_ref(), "t1").await, None);

    scratch.expire_lease("t1", AGO).await;
    assert_eq!(
        scratch.lease("t1").await,
        (Some("main:n1/p1".into()), false)
    );
    assert_eq!(take_over(store.as_ref(), "t1").await, Some(1));
    assert_eq!(scratch.attempts("t1").await, 1);
    assert_eq!(scratch.lease("t1").await, (Some("main:n2/p1".into()), true));
}

#[tokio::test]
async fn an_expired_sqlite_outbox_claim_lets_another_holder_claim_the_event() {
    let scratch = SqliteScratch::create().await;
    let store = scratch.store();
    finished_task(store.as_ref(), "t1").await;
    assert_eq!(
        scratch.outbox_claim("t1").await,
        (Some("n1/p1".into()), true)
    );
    assert!(claim_events(store.as_ref()).await.is_empty());

    scratch.expire_outbox_claim("t1", AGO).await;
    assert_eq!(
        scratch.outbox_claim("t1").await,
        (Some("n1/p1".into()), false)
    );
    assert_eq!(claim_events(store.as_ref()).await, ["t1"]);
    assert_eq!(
        scratch.outbox_claim("t1").await,
        (Some("n2/p1".into()), true)
    );
}

#[tokio::test]
async fn an_expired_surreal_lease_lets_another_claimer_take_the_task_over_and_counts_an_attempt() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let store = scratch.store();
            claimed_task(store.as_ref(), "t1").await;
            assert_eq!(scratch.attempts("t1").await, 0);
            assert_eq!(scratch.lease("t1").await, (Some("main:n1/p1".into()), true));
            assert_eq!(take_over(store.as_ref(), "t1").await, None);

            scratch.expire_lease("t1", AGO).await;
            assert_eq!(
                scratch.lease("t1").await,
                (Some("main:n1/p1".into()), false)
            );
            assert_eq!(take_over(store.as_ref(), "t1").await, Some(1));
            assert_eq!(scratch.attempts("t1").await, 1);
            assert_eq!(scratch.lease("t1").await, (Some("main:n2/p1".into()), true));
        })
        .await;
}

#[tokio::test]
async fn an_expired_surreal_outbox_claim_lets_another_holder_claim_the_event() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let store = scratch.store();
            finished_task(store.as_ref(), "t1").await;
            assert_eq!(
                scratch.outbox_claim("t1").await,
                (Some("n1/p1".into()), true)
            );
            assert!(claim_events(store.as_ref()).await.is_empty());

            scratch.expire_outbox_claim("t1", AGO).await;
            assert_eq!(
                scratch.outbox_claim("t1").await,
                (Some("n1/p1".into()), false)
            );
            assert_eq!(claim_events(store.as_ref()).await, ["t1"]);
            assert_eq!(
                scratch.outbox_claim("t1").await,
                (Some("n2/p1".into()), true)
            );
        })
        .await;
}

/// The waiting task `t1` is overdue once `pass` moved its end time.
async fn exercise_a_passed_deadline(store: &dyn Storage, pass: impl Future<Output = ()>) {
    let task = Task::new("t1", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    store
        .create_plain(&task, Input::Text("t".into()), None)
        .await;
    let overdue = async || store.overdue(None, 10).await.unwrap().tasks.len();
    assert_eq!(overdue().await, 0);
    pass.await;
    assert_eq!(overdue().await, 1);
}

#[tokio::test]
async fn a_scratch_passes_the_deadline_of_a_task_on_every_backend() {
    let sqlite = SqliteScratch::create().await;
    exercise_a_passed_deadline(sqlite.store().as_ref(), sqlite.pass_deadline("t1", AGO)).await;

    let Some(surreal) = SurrealScratch::create().await else {
        return;
    };
    surreal
        .remove_after(async {
            let store = surreal.store();
            exercise_a_passed_deadline(store.as_ref(), surreal.pass_deadline("t1", AGO)).await;
        })
        .await;
}

#[tokio::test]
async fn a_plain_create_and_finish_read_back_on_every_backend() {
    let sqlite = SqliteScratch::create().await;
    exercise_plain_create_and_finish(sqlite.store().as_ref()).await;

    let Some(surreal) = SurrealScratch::create().await else {
        return;
    };
    surreal
        .remove_after(async {
            exercise_plain_create_and_finish(surreal.store().as_ref()).await;
        })
        .await;
}

#[tokio::test]
async fn a_scratch_sets_back_a_tasks_position_and_when_a_machine_was_seen() {
    let sqlite = SqliteScratch::create().await;
    claimed_task(sqlite.store().as_ref(), "t1").await;
    sqlx::query(
        "INSERT INTO nodes (name, kind, place, process, last_seen)
         VALUES ('main-b', 'main', 'main', 'p1', 0)",
    )
    .execute(sqlite.pool())
    .await
    .unwrap();
    sqlite.set_queued_at("t1", AGO).await;
    sqlite.set_last_seen("main-b", AGO).await;
    let ago: (i64, i64) = sqlx::query_as(
        "SELECT unixepoch() - queued_at / 1000, unixepoch() - last_seen / 1000 FROM tasks, nodes",
    )
    .fetch_one(sqlite.pool())
    .await
    .unwrap();
    let expected = AGO.as_secs() as i64;
    for ago in [ago.0, ago.1] {
        assert!((expected..expected + 60).contains(&ago), "{ago}");
    }

    let Some(surreal) = SurrealScratch::create().await else {
        return;
    };
    surreal
        .remove_after(async {
            claimed_task(surreal.store().as_ref(), "t1").await;
            surreal
                .client()
                .query("CREATE type::record('nodes', 'main-b') SET name = 'main-b'")
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
            surreal.set_queued_at("t1", AGO).await;
            surreal.set_last_seen("main-b", AGO).await;
            let ago: Vec<i64> = surreal
                .client()
                .query(
                    "RETURN [duration::secs(time::now() - tasks:t1.queued_at),
                             duration::secs(time::now() - type::record('nodes', 'main-b').last_seen)]",
                )
                .await
                .unwrap()
                .take(0)
                .unwrap();
            assert_eq!(ago.len(), 2);
            for ago in ago {
                assert!((expected..expected + 60).contains(&ago), "{ago}");
            }
        })
        .await;
}
