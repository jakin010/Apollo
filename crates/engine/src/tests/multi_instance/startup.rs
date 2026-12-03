//! Instances starting: each is its own server, sharing only the database.

use std::sync::Arc;

use apollo_domain::TaskState;
use apollo_storage::testing::SurrealScratch;
use apollo_storage::{Storage, SurrealStorage};

use super::{Call, Origin, Reply, fleet_test};
use crate::Submission;
use crate::testing::NSFW;

/// Not ignored: checks the harness itself, so it runs wherever a SurrealDB
/// server is configured (CI included).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instances_share_only_the_database() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let a = fleet.start("a", NSFW).await;
        let b = fleet.start("b", NSFW).await;
        assert!(!Arc::ptr_eq(&a.engine.inner, &b.engine.inner));
        assert_ne!(a.engine.upload_dir(), b.engine.upload_dir());

        // A task A finishes is visible to B, through the database only.
        let t = a.submit(Submission::local_file()).await.id;
        a.wait_idle().await;
        fleet.log.delivered("a", &t).await;
        let seen = b
            .on({
                let t = t.clone();
                move |e| async move { e.get_task(&t).await.unwrap().unwrap() }
            })
            .await;
        assert_eq!(seen.state, TaskState::Failed);
        assert_eq!(fleet.log.finished(&t), [("a", TaskState::Failed)]);
        assert_eq!(fleet.log.count(|who, _| who == "b"), 1, "only B's read");

        // A download stalls until it is answered.
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download = origin.next("a downloads the input").await;
        assert_eq!(fleet.task(&t).await.state, TaskState::Processing);
        download.reply(Reply::Garbage);
        a.wait_idle().await;
        fleet.log.delivered("a", &t).await;
        let task = fleet.task(&t).await;
        assert_eq!(task.state, TaskState::Failed);
        assert_eq!(
            task.items[0].error.as_ref().map(|e| e.kind),
            Some(apollo_domain::ErrorKind::Decode),
            "{task:?}"
        );
        assert_eq!(origin.hits(), 1);

        // A held write waits for the test.
        let hold = a.hold_storage(1, |c| matches!(c, Call::CreateTask(_)));
        let submitting = a.spawn(|e| async move { e.submit(Submission::local_file(), None).await });
        hold.entered("a stores a task").await;
        assert!(!submitting.is_finished());
        hold.release();
        let t = submitting.await.unwrap().unwrap().id;
        a.wait_idle().await;
        fleet.log.delivered("a", &t).await;
        assert_eq!(fleet.tasks(None).await.len(), 3);
        assert_eq!(fleet.db.attempts(&t).await, 0);

        // A crash stops the instance's work where it is: the item's task is
        // dropped (giving back its place), though its download never ended.
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let _download = origin.next("a downloads the input").await;
        let engine_a = a.engine.clone();
        assert_eq!(engine_a.in_flight(), 1);
        let _ = a.crash();
        assert_eq!(engine_a.in_flight(), 0);
        assert_eq!(fleet.task(&t).await.state, TaskState::Processing);
    })
    .await;
}

/// Instances starting together on a new database all set its schema up:
/// SurrealDB refuses some of their racing schema writes, which are retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instances_starting_together_on_a_new_database_all_start() {
    // A race, so it takes a few rounds to show.
    for _ in 0..20 {
        let Some(db) = SurrealScratch::create_empty().await else {
            return;
        };
        let starts: Vec<_> = (0..8)
            .map(|_| {
                let config = db.config();
                tokio::spawn(async move { SurrealStorage::connect(&config).await?.migrate().await })
            })
            .collect();
        let mut failed = Vec::new();
        for start in starts {
            if let Err(e) = start.await.unwrap() {
                failed.push(e.to_string());
            }
        }
        db.remove().await;
        assert!(
            failed.is_empty(),
            "{} of 8 instances failed to start: {failed:?}",
            failed.len()
        );
    }
}
