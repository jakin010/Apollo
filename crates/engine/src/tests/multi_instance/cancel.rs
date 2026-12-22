//! Cancels and deletes through another instance: the instance running the
//! task learns of them at its next renewal, and the one that takes over a
//! task cancelled while its runner was dead finishes it cancelled.

use apollo_domain::TaskState;

use super::{Call, LEASE, Origin, SHORT_LEASE, fleet_test, wait_until};
use crate::scheduler::StopCause;
use crate::testing::config::CLASSIFY;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_through_another_instance_stops_the_run_at_its_next_renewal() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        // A renews its lease every third of a second: that's how it learns.
        let a = fleet.start("a", &format!("{SHORT_LEASE}{CLASSIFY}")).await;
        let b = fleet.start("b", CLASSIFY).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        // The download is never answered: only the cancel ends the run.
        let _download = origin.next("a downloads the input").await;

        b.cancel(&id).await;
        let task = fleet.finished(&id).await;
        a.idle().await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Cancelled, "{backend}: {task:?}");
        assert_eq!(
            fleet.log.finished(&id),
            [("a", TaskState::Cancelled)],
            "{backend}: the task's FINISHED webhooks"
        );
        assert_eq!(
            fleet.log.count(|who, c| who == "b" && c.changed(&id)),
            1,
            "{backend}: B wrote more than the cancel"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_through_another_instance_wins_over_a_deadline_that_passes_before_the_renewal() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        // The default lease: no renewal is due while the test runs.
        let a = fleet.start("a", CLASSIFY).await;
        let b = fleet.start("b", CLASSIFY).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;
        let run = a.fixture.run_of(&id).expect("a's run");

        b.cancel(&id).await;
        assert!(
            run.stop(StopCause::Expired),
            "{backend}: A learnt of the cancel before its deadline"
        );
        let task = fleet.finished(&id).await;
        a.idle().await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Cancelled, "{backend}: {task:?}");
        assert_eq!(task.error, None, "{backend}");
        assert_eq!(
            fleet.log.finished(&id),
            [("a", TaskState::Cancelled)],
            "{backend}: the task's FINISHED webhooks"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_through_another_instance_stops_the_run_and_nothing_more_lands() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let a = fleet.start("a", &format!("{SHORT_LEASE}{CLASSIFY}")).await;
        let b = fleet.start("b", CLASSIFY).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;

        let tomb = b.delete(&id).await;
        assert_eq!(tomb.state, TaskState::Deleted, "{backend}");
        // A finds its claim gone at its next renewal, and its run stops.
        wait_until(format!("a's run stops on {backend}"), async || {
            a.runs() == 0
        })
        .await;
        a.idle().await;
        b.idle().await;

        let landed = |who: &str| {
            fleet.log.count(|w, c| {
                w == who
                    && matches!(
                        c,
                        Call::SetTaskState(t, _, true)
                            | Call::WriteBatch(t, true)
                            | Call::FinishTask(t, _, true) if *t == id
                    )
            })
        };
        // A's processing write and running mark, both before the delete.
        assert_eq!(landed("a"), 2, "{backend}: A's writes that landed");
        assert_eq!(
            fleet
                .log
                .count(|_, c| matches!(c, Call::Webhook(t, ..) if *t == id)),
            0,
            "{backend}: webhook events of a deleted task"
        );
        assert_eq!(fleet.task(&id).await, tomb, "{backend}: the tombstone");
    })
    .await;
}

/// A task cancelled while its runner was dead is finished cancelled, without
/// running, by the instance that takes it: at its start on SQLite, from its
/// takeover once the lease lapsed on a shared database.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_cancelled_while_its_runner_was_dead_is_finished_cancelled_by_its_next_taker() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &toml).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;
        a.crash();

        // Cancelled through B, which doesn't run it: it is left unfinished.
        let b = fleet.start("b", &toml).await;
        b.cancel(&id).await;
        assert_eq!(fleet.task(&id).await.state, TaskState::Processing);
        b.recover().await;
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Cancelled, "{backend}: {task:?}");
        assert!(
            origin.next_within(LEASE).await.is_none(),
            "{backend}: B downloaded the input of a cancelled task"
        );
        assert_eq!(
            fleet.log.finished(&id),
            [("b", TaskState::Cancelled)],
            "{backend}"
        );
    })
    .await;
}
