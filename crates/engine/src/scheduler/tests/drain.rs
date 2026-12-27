//! Draining: what a draining (or drained) main takes no more, the runs a drain
//! waits for, and the stop's give-back within its limit.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::task::TaskState;
use apollo_storage::dto::Freed;
use apollo_storage::testing::PlantedLease;

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, hold, idle, image_submission, plant, scheduler,
    shared_store, stalled, submit_and_scheduler, tiny, until,
};
use crate::lifecycle::{HAND_BACK_LIMIT, Lifecycle};
use crate::scheduler::{Scheduler, Start};
use crate::submit::{Claim, RunsSubmitted};
use crate::testing::store::Scratch;

/// Longer than the line waits between two looks.
const A_FEW_LOOKS: Duration = Duration::from_millis(2500);

#[tokio::test]
async fn a_draining_main_takes_nothing_and_another_main_does() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(store.as_ref(), &live, &folders, "queued", None, None).await;
        let lifecycle = Lifecycle::new();
        let draining = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone());

        assert!(lifecycle.drain());
        assert!(draining.pass().await.is_empty(), "{}", scratch.name());
        assert_eq!(scratch.lease("queued").await.0, None);

        let other = scheduler(Arc::clone(&store), &live, &folders, OTHER_NODE, LONG);
        assert_eq!(other.pass().await, ["queued"]);
        let task = finished(store.as_ref(), "queued").await;
        assert_eq!(task.state, TaskState::Completed);
        idle(&other).await;
    })
    .await;
}

#[tokio::test]
async fn a_main_drained_by_hand_takes_nothing_until_undrained() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        // One is an upload of this main's, which nobody else can run.
        plant(store.as_ref(), &live, &folders, "open", None, None).await;
        plant(store.as_ref(), &live, &folders, "mine", None, Some(NODE)).await;
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone());

        assert!(lifecycle.set_drained(true));
        scheduler.take_work();
        tokio::time::sleep(A_FEW_LOOKS).await;
        assert!(scheduler.runs().is_empty(), "{}", scratch.name());
        for id in ["open", "mine"] {
            let task = store.get_task(id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Queued, "{id} on {}", scratch.name());
        }

        // Undrained, the line goes on.
        assert!(lifecycle.set_drained(false));
        for id in ["open", "mine"] {
            let task = finished(store.as_ref(), id).await;
            assert_eq!(task.state, TaskState::Completed, "{id}");
        }
        assert!(scheduler.hand_back_within(LONG).await);
        scheduler.stop_loops();
    })
    .await;
}

#[tokio::test]
async fn work_submitted_to_a_main_that_takes_none_starts_nothing() {
    for how in ["drain", "by hand", "stop"] {
        let scratch = Scratch::sqlite().await;
        let (live, folders) = tiny("");
        let store = scratch.store();
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone());
        plant(store.as_ref(), &live, &folders, "sent", None, None).await;
        let task = store.get_task("sent").await.unwrap().unwrap();
        let models = ["vit".to_string()];
        assert!(scheduler.start_now(&task, &models).is_some(), "{how}");

        match how {
            "drain" => assert!(lifecycle.drain()),
            "by hand" => assert!(lifecycle.set_drained(true)),
            _ => assert!(scheduler.hand_back_within(LONG).await),
        }
        assert!(scheduler.start_now(&task, &models).is_none(), "{how}");
        assert_eq!(scheduler.run_slots().snapshot().both().1, 0, "{how}");
    }
}

#[tokio::test]
async fn a_drain_waits_for_the_runs_and_leaves_the_waiting_work_in_the_line() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        for id in ["a-started", "b-waiting"] {
            plant(inner.as_ref(), &live, &folders, id, None, None).await;
        }
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(store, &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone())
            .with_max_concurrent(1, 1);
        // The run waits at its first write.
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["a-started"]);
        let started = scheduler.run_of("a-started").unwrap();

        assert!(lifecycle.drain());
        let draining = tokio::spawn({
            let scheduler = scheduler.clone();
            async move { scheduler.drain(Some(LONG)).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!draining.is_finished(), "waiting for the started run");
        assert!(!started.lost(), "the started run goes on");

        gate.release_call();
        assert!(draining.await.unwrap(), "every run ended");
        let task = inner.get_task("a-started").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(scheduler.admission().in_flight(), 0);
        let task = inner.get_task("b-waiting").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued, "{}", scratch.name());
        assert_eq!(scratch.attempts("b-waiting").await, 0);
    })
    .await;
}

#[tokio::test]
async fn a_drain_gives_up_waiting_after_its_limit_or_at_a_forced_stop() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "slow", None, None).await;
        let lifecycle = Lifecycle::new();
        let scheduler =
            scheduler(store, &live, &folders, NODE, LONG).with_lifecycle(lifecycle.clone());
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["slow"]);
        let run = scheduler.run_of("slow").unwrap();
        assert!(lifecycle.drain());

        let started = Instant::now();
        assert!(!scheduler.drain(Some(Duration::from_millis(300))).await);
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(300) && took < Duration::from_secs(2),
            "{}: gave up after {took:?}",
            scratch.name()
        );

        // No limit: until a second signal.
        let draining = tokio::spawn({
            let scheduler = scheduler.clone();
            async move { scheduler.drain(None).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!draining.is_finished());
        lifecycle.force();
        assert!(
            !tokio::time::timeout(Duration::from_secs(1), draining)
                .await
                .expect("a forced stop ends the wait")
                .unwrap()
        );

        // The stop gives the task back: no attempt counted, no place held.
        assert!(scheduler.hand_back_within(LONG).await);
        assert!(run.lost());
        assert_eq!(scratch.lease("slow").await.0, None);
        gate.release_call();
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
        let attempts = hold(inner.as_ref(), "slow", "next").await;
        assert_eq!(attempts, Some(0), "a give-back is no crash");
    })
    .await;
}

/// A claim `token` just written for a submitted task.
fn just_claimed(token: &str) -> Claim {
    Claim {
        token: token.into(),
        claimed_at: Instant::now(),
        freed: Freed::given_back(Place::Any),
        ends_in: None,
    }
}

#[tokio::test]
async fn after_a_stop_a_submitted_task_is_given_back_and_nothing_is_taken() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        assert!(scheduler.hand_back_within(LONG).await);
        assert!(scheduler.closing());

        let lease = PlantedLease::new("late-claim", NODE, PROCESS, LONG);
        plant(store.as_ref(), &live, &folders, "late", Some(&lease), None).await;
        let task = store.get_task("late").await.unwrap().unwrap();
        scheduler.run_submitted(&task, just_claimed("late-claim"), Start::unlimited());
        assert!(scheduler.run_of("late").is_none(), "not run");
        assert_eq!(scheduler.admission().in_flight(), 0);
        let deadline = Instant::now() + Duration::from_secs(10);
        while scratch.lease("late").await.0.is_some() {
            let name = scratch.name();
            assert!(Instant::now() < deadline, "{name}: never given back");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        assert!(scheduler.pass().await.is_empty());
        assert_eq!(scratch.lease("late").await.0, None);
        assert_eq!(scratch.attempts("late").await, 0);
    })
    .await;
}

/// The counted crashes of `id` once it is held anew after its lapse; before a
/// lapse is freed it is still held.
async fn crashes(scratch: &Scratch, scheduler: &Scheduler, id: &str) -> u32 {
    scratch.expire_lease(id, Duration::from_secs(1)).await;
    scheduler
        .contact()
        .connected_since(Instant::now() - 2 * LONG);
    scheduler.clean_up_once().await;
    scratch.attempts(id).await
}

#[tokio::test]
async fn a_stop_gives_back_only_its_own_claims_and_those_waiting_for_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        for (id, node, process) in [
            ("theirs", OTHER_NODE, "process-0"),
            ("mine", NODE, PROCESS),
            ("stopped", NODE, PROCESS),
        ] {
            let lease = PlantedLease::new(id, node, process, LONG);
            plant(store.as_ref(), &live, &folders, id, Some(&lease), None).await;
        }
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let _run = scheduler.hold_claim("mine", "mine", Instant::now());
        // A run that ended for want of a renewal, its claim not given back
        // yet.
        let ended = scheduler.hold_claim("stopped", "stopped", Instant::now());
        scheduler.claims().give_back_later(&ended.lease);
        drop(ended);

        assert!(scheduler.hand_back_within(LONG).await);
        for id in ["mine", "stopped"] {
            let attempts = hold(store.as_ref(), id, "later").await;
            assert_eq!(attempts, Some(0), "{}: {id}", scratch.name());
        }
        // Not this main's claim: once it lapses that is a crash.
        assert_eq!(crashes(scratch, &scheduler, "theirs").await, 1);
    })
    .await;
}

#[tokio::test]
async fn a_stop_on_a_stalled_database_gives_up_after_its_limit() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let mine = PlantedLease::new("mine", NODE, PROCESS, LONG);
        plant(inner.as_ref(), &live, &folders, "mine", Some(&mine), None).await;
        let stopping = scheduler(store, &live, &folders, NODE, LONG);
        let _run = stopping.hold_claim("mine", "mine", Instant::now());

        // The database stops answering as the main stops.
        gate.shut();
        let started = Instant::now();
        assert!(!stopping.hand_back_within(Duration::from_millis(300)).await);
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(300) && took < Duration::from_secs(1),
            "{}: gave up after {took:?}",
            scratch.name()
        );

        // Not given back: its lapse counts a crash.
        gate.open();
        let other = scheduler(Arc::clone(&inner), &live, &folders, OTHER_NODE, LONG);
        assert_eq!(crashes(scratch, &other, "mine").await, 1);
    })
    .await;
}

#[tokio::test]
async fn a_stop_waits_for_a_submission_that_is_being_stored_and_gives_its_claim_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (live, _folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let (submit, scheduler) = submit_and_scheduler(&store, &live);
        let submission = image_submission(&submit).await;
        gate.hold_call("store_task");
        let classifying = tokio::spawn({
            let live = Arc::clone(&live);
            async move { submit.classify(&live, submission, None).await }
        });
        let storing = || gate.lines().iter().any(|line| line == "store_task");
        assert!(until(Duration::from_secs(10), storing).await, "{name}");
        // Its caller is gone; the store goes on.
        classifying.abort();

        let stopping = tokio::spawn({
            let scheduler = scheduler.clone();
            async move { scheduler.hand_back_within(LONG).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!stopping.is_finished(), "{name}: the store goes on");
        gate.release_call();
        assert!(stopping.await.unwrap(), "{name}");

        let states = inner.count_tasks_by_state().await.unwrap();
        assert!(
            states.contains(&(TaskState::Queued, 1)),
            "{name}: {states:?}"
        );
        assert!(scheduler.claims().waiting_to_give_back().is_empty());
        assert!(scheduler.runs().is_empty(), "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_stop_gives_the_runs_back_while_the_line_still_waits_for_a_lost_take() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "running", None, None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        gate.hold_call("write_batch");
        scheduler.take_work();
        assert!(
            until(Duration::from_secs(10), || scheduler
                .run_of("running")
                .is_some())
            .await
        );
        // This take gets no answer, so the line asks for its claim a few
        // seconds long.
        gate.fail_call("take", 0, 1);
        let takes = || gate.lines().iter().filter(|line| *line == "take").count();
        plant(inner.as_ref(), &live, &folders, "lost", None, None).await;
        assert!(
            until(Duration::from_secs(10), || takes() == 2).await,
            "{name}"
        );

        assert!(
            !scheduler.hand_back_within(Duration::from_secs(1)).await,
            "{name}"
        );
        let running = inner.get_task("running").await.unwrap().unwrap();
        assert_eq!(running.state, TaskState::Queued, "{name}");
        assert_eq!(scratch.lease("running").await.0, None, "{name}");
        gate.release_call();
        assert!(scheduler.hand_back_within(LONG).await, "{name}");
        assert_eq!(scratch.attempts("running").await, 0, "{name}");
        idle(&scheduler).await;
        scheduler.stop_loops();
    })
    .await;
}

#[tokio::test]
async fn a_stop_waits_a_few_seconds_for_a_store_without_an_answer_and_gives_its_claim_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let stopping = scheduler(store, &live, &folders, NODE, LONG);
        let claims = stopping.claims();
        for id in ["late", "never"] {
            claims.give_back_unanswered(id, id.into(), Freed::given_back(Place::Any));
        }

        let began = Instant::now();
        let stop = tokio::spawn({
            let stopping = stopping.clone();
            async move { stopping.hand_back_within(HAND_BACK_LIMIT).await }
        });
        // It asked for both twice, and only then the store lands.
        let frees = || gate.lines().iter().filter(|line| *line == "free").count();
        assert!(
            until(Duration::from_secs(10), || frees() >= 4).await,
            "{name}"
        );
        let lease = PlantedLease::new("late", NODE, PROCESS, LONG);
        plant(inner.as_ref(), &live, &folders, "late", Some(&lease), None).await;

        assert!(stop.await.unwrap(), "{name}: the stop is a clean one");
        assert!(began.elapsed() < HAND_BACK_LIMIT, "{name}");
        assert_eq!(scratch.lease("late").await.0, None, "{name}");
        assert_eq!(hold(inner.as_ref(), "late", "next").await, Some(0));
    })
    .await;
}
