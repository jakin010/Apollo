//! Draining before a stop: a draining instance still runs what it is sent,
//! waits for its runs, and takes nothing over from other instances; a stop
//! hands its claims back, and one that can't reach the database ends at the
//! hand-back limit. A drain by hand (`apollo drain`) takes nothing over
//! either, until it is undone.

use std::time::{Duration, Instant};

use apollo_domain::TaskState;

use super::{Call, LEASE, Origin, Reply, SHORT_LEASE, fleet_test, shared_fleet_test};
use crate::HAND_BACK_LIMIT;
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draining_instance_takes_nothing_over_and_one_that_is_not_does() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        assert!(b.fixture.lifecycle().drain());
        // A dies running a task while B drains.
        let a = fleet.start("a", &toml).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;
        a.crash();

        // The claim lapses within a lease: B takes nothing, however long.
        let taken = origin.next_within(4 * LEASE).await;
        assert!(taken.is_none(), "B took the task over while draining");
        assert_eq!(fleet.log.claims("b", &id), 0, "B's claims");

        // An instance that isn't draining takes it, counting the crash.
        let c = fleet.start("c", &toml).await;
        c.recover().await;
        origin
            .next("c takes the task over")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        c.idle().await;
        b.idle().await;
        assert_eq!((task.state, task.attempts), (TaskState::Completed, 1));
        assert_eq!(fleet.log.finished(&id), [("c", TaskState::Completed)]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_drained_by_hand_takes_nothing_over_until_undrained() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let lifecycle = b.fixture.lifecycle();
        assert!(lifecycle.set_drained(true));
        let a = fleet.start("a", &toml).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;
        a.crash();

        let taken = origin.next_within(4 * LEASE).await;
        assert!(taken.is_none(), "B took the task over while drained");
        assert_eq!(fleet.log.claims("b", &id), 0, "B's claims");

        // Undrained, it takes the task over, counting the crash's attempt.
        assert!(lifecycle.set_drained(false));
        origin
            .next("b takes the task over")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        b.idle().await;
        assert_eq!((task.state, task.attempts), (TaskState::Completed, 1));
        assert_eq!(fleet.log.finished(&id), [("b", TaskState::Completed)]);
    })
    .await;
}

/// A drain waits for the run going on, which finishes here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drain_waits_for_the_running_task_to_finish() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let a = fleet.start("a", CLASSIFY).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let download = origin.next("a downloads the input").await;

        let drain = a.spawn(|f| async move { f.drain(Some(super::WAIT)).await });
        // Not before the run ends.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!drain.is_finished(), "{backend}: the drain ended first");
        download.reply(Reply::Body(ppm(8, 8, 1)));
        assert!(drain.await.unwrap(), "{backend}: the drain gave up");
        // Read before anything else waits: the run had ended when the drain
        // returned.
        let (task, runs) = (fleet.task(&id).await, a.runs());
        assert_eq!(
            (task.state, runs),
            (TaskState::Completed, 0),
            "{backend}: (the task, A's runs) once the drain returned: {task:?}"
        );
        a.idle().await;
        assert_eq!(fleet.log.finished(&id), [("a", TaskState::Completed)]);
    })
    .await;
}

/// A graceful stop hands its tasks back, a task submitted while it drained
/// included, for the next instance to take at once, counting no attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_graceful_stop_hands_its_tasks_back_uncounted() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let a = fleet.start("a", CLASSIFY).await;
        let first = a.classify_url(&origin.url("/first.ppm")).await;
        let download_first = origin.next("a downloads the input").await;
        // A drains before it stops: what it is sent meanwhile still runs.
        assert!(a.fixture.lifecycle().drain());
        let late = a.classify_url(&origin.url("/late.ppm")).await;
        let download_late = origin
            .next("a downloads the input sent while draining")
            .await;

        let handed_back = a.on(|f| async move { f.stop(HAND_BACK_LIMIT).await }).await;
        assert!(handed_back, "{backend}: the hand-back timed out");
        assert_eq!(
            fleet
                .log
                .count(|who, c| who == "a" && *c == Call::Release(2)),
            1,
            "{backend}: A handed both claims back at once"
        );
        // A's runs stopped: what they fetched changes nothing.
        download_first.reply(Reply::Body(ppm(8, 8, 1)));
        download_late.reply(Reply::Body(ppm(8, 8, 1)));
        a.idle().await;

        let b = fleet.start("b", CLASSIFY).await;
        assert_eq!(b.recover().await, 2, "{backend}: tasks B took at its start");
        for _ in 0..2 {
            origin
                .next("b downloads a handed-back task's input")
                .await
                .reply(Reply::Body(ppm(8, 8, 1)));
        }
        for id in [&first, &late] {
            let task = fleet.finished(id).await;
            assert_eq!(
                (task.state, task.attempts),
                (TaskState::Completed, 0),
                "{backend}: {id}"
            );
            // The FINISHED event goes out after the task is stored.
            fleet.delivered("b", id).await;
            assert_eq!(fleet.log.finished(id), [("b", TaskState::Completed)]);
            // Only its running mark.
            assert_eq!(fleet.log.batches("a", id), 1, "{backend}: A's batches");
        }
        b.idle().await;
    })
    .await;
}

/// A stop whose renewals and hand-back hang ends at the hand-back limit;
/// its claim lapses, and the next taker counts an attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_on_a_stalled_link_ends_within_the_limit() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &toml).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;

        let _cut = a.hold_storage(usize::MAX, |c| {
            matches!(c, Call::Renew(_) | Call::Release(_))
        });
        let started = Instant::now();
        let handed_back = a
            .on(|f| async move {
                f.lifecycle().drain();
                f.stop(HAND_BACK_LIMIT).await
            })
            .await;
        let took = started.elapsed();
        assert!(!handed_back, "{backend}");
        assert!(
            took >= HAND_BACK_LIMIT && took < HAND_BACK_LIMIT + Duration::from_secs(1),
            "{backend}: gave up after {took:?}"
        );
        a.crash();

        let b = fleet.start("b", &toml).await;
        b.recover().await;
        origin
            .next("b takes the task over")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        b.idle().await;
        assert_eq!(
            (task.state, task.attempts),
            (TaskState::Completed, 1),
            "{backend}"
        );
        assert_eq!(fleet.log.finished(&id), [("b", TaskState::Completed)]);
    })
    .await;
}
