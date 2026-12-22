//! Leases lost mid-task: the instance that takes the task over runs its
//! stored revision, keeps the steps finished before, runs the rest, and the
//! task gets one FINISHED event. A crash loses the lease on every backend
//! (on SQLite the next instance to start takes the task); on a shared
//! database a runner cut off from it loses its lease while it still runs.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use apollo_domain::TaskState;
use apollo_domain::slot::Slot;
use apollo_domain::task::StepState;
use apollo_storage::dto::Update;

use super::{Call, Fleet, Origin, Reply, SHORT_LEASE, fleet_test, shared_fleet_test, wait_until};
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

/// The plan `classify` in two stages: the tiny vit as `first`, then as
/// `second`.
const TWO_STAGES: &str = r#"
    [models.first]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.second]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "first" }]
    [[plans.classify.stages]]
    steps = [{ model = "second" }]
"#;

/// The plan `classify` compiled otherwise: the tiny vit `vit` and, beside
/// it, the tiny vit `extra`.
const CLASSIFY_AND_EXTRA: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.extra]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "vit" }, { model = "extra" }]
"#;

/// The task's stored results, by step.
async fn results(fleet: &Fleet, id: &str) -> BTreeMap<String, Update> {
    fleet
        .store
        .results(id)
        .await
        .unwrap()
        .into_iter()
        .map(|(Slot::Unit { step, .. }, update)| (step.to_string(), update))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_whose_lease_a_crash_lost_mid_task_reruns_only_its_unfinished_steps_and_finishes_once()
 {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{TWO_STAGES}");
        let a = fleet.start("a", &toml).await;
        // A runs `first` and stores its result, then is held at marking
        // `second` running (its third batch), and crashes there.
        let batch = AtomicUsize::new(0);
        let second = a.hold_storage(1, move |c| {
            matches!(c, Call::WriteBatch(..)) && batch.fetch_add(1, Ordering::SeqCst) == 2
        });
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        origin
            .next("a downloads the input")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        second.entered("a marks `second` running").await;
        let before = results(fleet, &id).await;
        assert_eq!(before["first"].state, StepState::Done, "{backend}");
        a.crash();

        // B starts after the crash, and takes the task over: at its start on
        // SQLite, once A's lease lapsed on a shared database.
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        origin
            .next("b takes the task over and downloads the input")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!(task.attempts, 1, "{backend}: a crash counts one attempt");
        let after = results(fleet, &id).await;
        assert!(
            after["first"] == before["first"],
            "{backend}: `first` was run again"
        );
        assert_eq!(after["second"].state, StepState::Done, "{backend}");
        // `second` marked running, then its result: `first` wasn't written.
        assert_eq!(fleet.log.batches("b", &id), 2, "{backend}: B's batches");
        assert_eq!(fleet.log.finishes(&id), 1, "{backend}: finishes");
        assert_eq!(
            fleet.log.finished(&id),
            [("b", TaskState::Completed)],
            "{backend}: the task's FINISHED webhooks"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_taken_over_runs_its_stored_revision_whatever_the_taking_instance_compiles() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        // A compiles `classify` as `vit` alone, B as `vit` and `extra`.
        let a = fleet.start("a", &format!("{SHORT_LEASE}{CLASSIFY}")).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let revision = fleet.task(&id).await.revision;
        let _download = origin.next("a downloads the input").await;
        a.crash();

        let b = fleet
            .start("b", &format!("{SHORT_LEASE}{CLASSIFY_AND_EXTRA}"))
            .await;
        b.recover().await;
        origin
            .next("b takes the task over and downloads the input")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!(task.revision, revision, "{backend}");
        let steps: Vec<(String, StepState)> = results(fleet, &id)
            .await
            .into_iter()
            .map(|(step, update)| (step, update.state))
            .collect();
        assert_eq!(
            steps,
            [("vit".to_string(), StepState::Done)],
            "{backend}: B ran its own compile of the plan"
        );
        assert_eq!(fleet.log.finished(&id), [("b", TaskState::Completed)]);
    })
    .await;
}

/// A runner whose renewals don't reach the database loses its lease while it
/// still runs: the instance that takes the task over finishes it, and the
/// old runner's later writes and finish land nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runner_whose_lease_was_taken_over_writes_nothing_more_and_the_task_finishes_once() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &toml).await;
        // A's renewals and hand-backs hang: it can neither keep its lease
        // nor give it up.
        let cut = a.hold_storage(usize::MAX, |c| {
            matches!(c, Call::Renew(_) | Call::Release(_))
        });
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let download_a = origin.next("a downloads the input").await;
        cut.entered("a renews its lease").await;

        // A's lease lapses; B takes the task over and finishes it.
        origin
            .next("b takes the lapsed task over")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        b.idle().await;
        assert_eq!(task.state, TaskState::Completed, "{task:?}");

        // A's download ends: its run goes on, and finds its claim gone.
        download_a.reply(Reply::Body(ppm(8, 8, 1)));
        wait_until("a's run ends", async || a.runs() == 0).await;
        // Its hand-back goes through now, and finds the task taken.
        cut.open();
        wait_until("a hands its claim back", async || {
            fleet
                .log
                .count(|who, c| who == "a" && *c == Call::Release(0))
                > 0
        })
        .await;
        a.idle().await;

        assert_eq!(fleet.task(&id).await.attempts, 1);
        // Only the running mark before B's claim.
        assert_eq!(fleet.log.batches("a", &id), 1, "A's batches that landed");
        assert_eq!(fleet.log.finishes(&id), 1, "finishes");
        assert_eq!(fleet.log.finished(&id), [("b", TaskState::Completed)]);
    })
    .await;
}
