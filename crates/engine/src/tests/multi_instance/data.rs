//! Tasks shared through the database: submitted to one instance, read,
//! run and finished as one task by all of them.

use apollo_domain::TaskState;

use super::{Call, Origin, Reply, fleet_test};
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_classify_submitted_to_one_of_two_instances_finishes_there_once() {
    fleet_test(async |fleet| {
        let a = fleet.start("a", CLASSIFY).await;
        let b = fleet.start("b", CLASSIFY).await;
        a.recover().await;
        b.recover().await;

        let id = a.classify(ppm(8, 8, 1)).await;
        let task = fleet.finished(&id).await;
        a.idle().await;
        b.idle().await;

        let backend = fleet.backend;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!(b.task(&id).await.state, TaskState::Completed, "{backend}");
        assert!(
            fleet.log.changes("a", &id) > 0,
            "{backend}: a never wrote it"
        );
        assert_eq!(
            fleet.log.changes("b", &id),
            0,
            "{backend}: b wrote, claimed or delivered a task a ran"
        );
        assert_eq!(
            fleet.log.finished(&id),
            [("a", TaskState::Completed)],
            "{backend}: the task's FINISHED webhooks"
        );
        a.stop().await;
        b.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_request_id_through_two_instances_makes_one_task() {
    fleet_test(async |fleet| {
        let a = fleet.start("a", CLASSIFY).await;
        let b = fleet.start("b", CLASSIFY).await;
        let backend = fleet.backend;
        for owner in [Some("alice"), None] {
            let request_id = format!("r-{}", owner.unwrap_or("anonymous"));
            // A stores the first try; a client's retry reaches B meanwhile,
            // which gets as far as storing a task; then both stores go ahead
            // at once, so their writes overlap.
            let store_a = a.hold_storage(1, |c| matches!(c, Call::CreateTask(..)));
            let store_b = b.hold_storage(1, |c| matches!(c, Call::CreateTask(..)));
            let first = a.spawn_request(ppm(8, 8, 1), &request_id, owner);
            store_a.entered("a stores the task").await;
            let retry = b.spawn_request(ppm(8, 8, 1), &request_id, owner);
            store_b.entered("b gets as far as storing a task").await;
            store_a.release();
            store_b.release();
            let first = first.await.unwrap();
            let retry = retry.await.unwrap();

            let stored = fleet.requested(owner, &request_id).await;
            assert_eq!(stored.len(), 1, "{backend}, owner {owner:?}: {stored:?}");
            assert_eq!(first.id, retry.id, "{backend}, owner {owner:?}");
            assert_ne!(
                first.existing, retry.existing,
                "{backend}, owner {owner:?}: exactly one is the existing task"
            );
            fleet.finished(&first.id).await;
        }
        a.idle().await;
        b.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_held_on_one_instance_reads_processing_on_the_other_until_it_finishes() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let a = fleet.start("a", CLASSIFY).await;
        let b = fleet.start("b", CLASSIFY).await;
        a.recover().await;
        b.recover().await;
        let backend = fleet.backend;

        let id = a.classify_url(&origin.url("/held.ppm")).await;
        let download = origin.next("a downloads the input").await;
        assert_eq!(download.path, "/held.ppm");
        assert_eq!(b.task(&id).await.state, TaskState::Processing, "{backend}");

        download.reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!(b.task(&id).await.state, TaskState::Completed, "{backend}");
        a.idle().await;
        b.idle().await;
    })
    .await;
}
