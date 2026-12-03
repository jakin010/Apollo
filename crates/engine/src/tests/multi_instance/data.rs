//! Per-instance state behind shared data: request_id locks and change
//! notifications.

use std::time::{Duration, Instant};

use super::{Call, Fleet, Instance, Origin, Reply, fleet_test};
use crate::Submission;
use crate::testing::NSFW;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_request_id_through_two_instances_makes_two_tasks() {
    fleet_test(|fleet| async move {
        let a = fleet.start("a", NSFW).await;
        let b = fleet.start("b", NSFW).await;

        /// Submit `owner`'s `request_id` through A, then (a client's retry)
        /// through B while A is still storing the first try; then both
        /// stores go ahead at once. Returns the number of tasks with that
        /// key, whether both got the same task, and whether exactly one was
        /// flagged as existing.
        async fn twice(
            fleet: &Fleet, a: &Instance, b: &Instance, owner: Option<&str>, request_id: &str,
        ) -> (usize, bool, bool) {
            let keyed = || Submission {
                request_id: Some(request_id.to_string()),
                ..Submission::local_file()
            };
            let (first, retry) = (keyed(), keyed());
            let (owner_a, owner_b) = (owner.map(String::from), owner.map(String::from));
            let store_a = a.hold_storage(1, |c| matches!(c, Call::CreateTask(_)));
            let store_b = b.hold_storage(1, |c| matches!(c, Call::CreateTask(_)));
            let first = a.spawn(move |e| async move { e.submit(first, owner_a).await });
            store_a.entered("a stores the task").await;
            let retry = b.spawn(move |e| async move { e.submit(retry, owner_b).await });
            store_b.entered("b gets as far as storing a task").await;
            // Both stores go ahead at once, so their writes overlap.
            store_a.release();
            store_b.release();
            let first = first.await.unwrap().unwrap();
            let retry = retry.await.unwrap().unwrap();
            a.wait_idle().await;
            b.wait_idle().await;
            fleet.log.settled("a", &first.id).await;
            fleet.log.settled("b", &retry.id).await;
            let tasks = fleet
                .tasks(None)
                .await
                .into_iter()
                .filter(|t| {
                    t.owner.as_deref() == owner && t.request_id.as_deref() == Some(request_id)
                })
                .count();
            // Either may have stored it; the other got it as existing.
            (
                tasks,
                retry.id == first.id,
                first.existing != retry.existing,
            )
        }

        let alice = twice(&fleet, &a, &b, Some("alice"), "r").await;
        let nobody = twice(&fleet, &a, &b, None, "r-anon").await;
        assert_eq!(
            [alice, nobody],
            [(1, true, true); 2],
            "the same request_id through two instances made separate tasks, for \
             alice and for no owner: (tasks with the key, both got the same \
             task, exactly one flagged existing)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_on_another_instance_misses_the_finish() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let a = fleet.start("a", NSFW).await;
        let b = fleet.start("b", NSFW).await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download = origin.next("a downloads the input").await;

        // A client waits for the task through B (`wait_seconds`, WatchTask).
        let waiting = b.spawn({
            let t = t.clone();
            move |e| async move {
                let started = Instant::now();
                let task = e
                    .wait_for(&t, Duration::from_secs(5))
                    .await
                    .unwrap()
                    .unwrap();
                (task.state, started.elapsed())
            }
        });
        fleet
            .log
            .wait_for("b's wait reads the task", |who, c| {
                who == "b" && matches!(c, Call::GetTask(id) if *id == t)
            })
            .await;
        download.reply(Reply::Garbage);
        fleet.log.delivered("a", &t).await;
        let (state, took) = waiting.await.unwrap();

        assert!(
            state.is_terminal() && took < Duration::from_secs(4),
            "B's wait missed A finishing the task: after {took:?} it returned {state:?}"
        );
    })
    .await;
}
