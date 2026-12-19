//! Instances starting: each is its own server on the engine handle, sharing
//! only the database.

use apollo_config::{Backend, DatabaseConfig, SqliteConfig};
use apollo_domain::TaskState;
use apollo_domain::plan::PlanChoice;
use apollo_storage::dto::TaskQuery;
use apollo_storage::testing::store::SurrealScratch;

use super::{Call, scratch_fleet_test};
use crate::tasks::TaskView;
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

fn classify() -> PlanChoice {
    PlanChoice::Named("classify".into())
}

/// Checks the harness's handle instances themselves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handle_instances_share_only_the_database() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let a = fleet.start_handle("a", CLASSIFY).await;
        let b = fleet.start_handle("b", CLASSIFY).await;
        assert_ne!(a.engine().node(), b.engine().node());
        assert_ne!(a.engine().upload_dir(), b.engine().upload_dir());

        // A task A finishes is visible to B, through the database only.
        let t = a.classify(classify(), ppm(8, 8, 1)).await;
        let task = a.finished(&t).await;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        fleet.delivered("a", &t).await;
        let seen = b
            .on({
                let t = t.clone();
                move |e| async move { e.get(&t, TaskView::Default).await.unwrap().unwrap() }
            })
            .await;
        assert_eq!(seen.task.state, TaskState::Completed, "{backend}");
        assert_eq!(seen.task.results, task.results, "{backend}");
        assert_eq!(fleet.log.finished(&t), [("a", TaskState::Completed)]);
        assert_eq!(
            fleet.log.count(|who, _| who == "b"),
            0,
            "{backend}: b only read"
        );

        // A held write waits for the test.
        let hold = a.hold_storage(1, |c| matches!(c, Call::CreateTask(_)));
        let submitting = a.spawn_classify(classify(), ppm(8, 8, 2));
        hold.entered("a stores a task").await;
        assert!(!submitting.is_finished());
        hold.release();
        let t = submitting.await.unwrap();
        a.finished(&t).await;
        fleet.delivered("a", &t).await;
        let everyone = TaskQuery {
            owner: None,
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 100,
            after: None,
        };
        let stored = fleet.store.list_tasks(&everyone).await.unwrap().tasks;
        assert_eq!(stored.len(), 2, "{backend}: the task is stored once");
        assert_eq!(scratch.attempts(&t).await, 0, "{backend}");

        // A crash stops the instance's work where it is: its run is gone,
        // giving back its place, though the task it held stays processing
        // until its claim lapses.
        let hold = a.hold_storage(1, |c| matches!(c, Call::WriteBatch(..)));
        let t = a.classify(classify(), ppm(8, 8, 3)).await;
        hold.entered("a writes the task's results").await;
        let engine_a = a.engine().clone();
        assert_eq!(a.runs(), 1);
        assert_eq!(engine_a.inspect().in_flight(), 1, "{backend}");
        a.crash();
        assert_eq!(engine_a.inspect().runs(), 0, "{backend}");
        assert_eq!(engine_a.inspect().in_flight(), 0, "{backend}");
        assert_eq!(
            fleet.task(&t).await.state,
            TaskState::Processing,
            "{backend}"
        );
        let results = fleet
            .log
            .count(|_, c| matches!(c, Call::WriteBatch(id, _) if *id == t));
        assert_eq!(results, 0, "{backend}: the held results were written");
        b.idle().await;
    })
    .await;
}

/// Instances starting together on a new database all set its schema up.
/// On SQLite, the opens that find the new file locked wait for the lock.
/// SurrealDB refuses some of their racing schema writes, which are retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instances_starting_together_on_a_new_database_all_start() {
    // A race, so it takes a few rounds to show.
    for _ in 0..20 {
        let dir = tempfile::tempdir().unwrap();
        let database = DatabaseConfig {
            backend: Backend::Sqlite,
            sqlite: Some(SqliteConfig {
                path: dir.path().join("apollo.db").to_string_lossy().into_owned(),
                ..Default::default()
            }),
            ..Default::default()
        };
        start_together(&database).await;
    }
    for _ in 0..20 {
        let Some(surreal) = SurrealScratch::create_empty().await else {
            return;
        };
        let database = DatabaseConfig {
            backend: Backend::Surrealdb,
            surrealdb: Some(surreal.config()),
            ..Default::default()
        };
        surreal.remove_after(start_together(&database)).await;
    }
}

/// Opens the store on `database` from 8 instances at once, as each
/// instance's start does; every one must start.
async fn start_together(database: &DatabaseConfig) {
    let starts: Vec<_> = (0..8)
        .map(|_| {
            let database = database.clone();
            tokio::spawn(async move { apollo_storage::store::open(&database).await.map(|_| ()) })
        })
        .collect();
    let mut failed = Vec::new();
    for start in starts {
        if let Err(e) = start.await.unwrap() {
            failed.push(e.to_string());
        }
    }
    assert!(
        failed.is_empty(),
        "{} of 8 instances failed to start: {failed:?}",
        failed.len()
    );
}
