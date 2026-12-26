//! Draining for a stop: what a draining (or drained) node still takes over,
//! the claims a drain hands back at once, the runs it waits for, and the
//! stop's hand-back within its limit.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::task::{TaskState, WorkClass};
use apollo_storage::{ClaimMode, ClaimQuery, Lease};

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, idle, judging, plant, plant_pinned_judge, scheduler,
    screened_by, shared_store, stalled, tiny, until, watched_secret,
};
use crate::lifecycle::Lifecycle;
use crate::scheduler::Scheduler;
use crate::scheduler::claim::{PAGE, PASS_PAGES};
use crate::submit::{Claim, RunsSubmitted};
use crate::testing::config::JUDGED;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

/// A short lease, so the takeover loop ticks every 200 ms.
const SHORT: Duration = Duration::from_millis(600);

/// The pin's grace of a [`LONG`] lease: long enough that no pin lapses.
const GRACE: Duration = Duration::from_secs(600);

/// Whether a claim of the tasks nobody holds, by another node, finds `id`.
async fn nobodys(store: &dyn apollo_storage::store::Storage, id: &str) -> bool {
    store
        .claimable_tasks(&ClaimQuery::new(ClaimMode::Open, OTHER_NODE, GRACE, 10))
        .await
        .unwrap()
        .iter()
        .any(|candidate| candidate.id == id)
}

#[tokio::test]
async fn a_draining_node_takes_nothing_over_and_another_node_does() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(store.as_ref(), &live, &folders, "queued", None, None).await;
        let lifecycle = Lifecycle::new();
        let draining = scheduler(Arc::clone(&store), &live, &folders, NODE, SHORT)
            .with_lifecycle(lifecycle.clone());

        assert!(lifecycle.drain());
        assert!(draining.claim_pass().await.unwrap().is_empty());
        // Nor does the takeover loop, a few of its ticks on.
        let lookout = draining.spawn_takeover();
        tokio::time::sleep(SHORT * 2).await;
        lookout.abort();
        assert!(draining.runs().is_empty(), "{}", scratch.name());
        assert!(nobodys(store.as_ref(), "queued").await);

        let other = scheduler(Arc::clone(&store), &live, &folders, OTHER_NODE, LONG);
        assert_eq!(other.claim_pass().await.unwrap(), ["queued"]);
        assert_eq!(
            finished(store.as_ref(), "queued").await.state,
            TaskState::Completed
        );
        idle(&other).await;
    })
    .await;
}

#[tokio::test]
async fn a_claim_pass_waiting_to_look_again_ends_at_a_drain() {
    // A drain for a stop, then one by hand (`apollo drain`), then a stop's
    // hand-back alone, as an embedder whose lifecycle never drains stops.
    for how in ["drain", "by hand", "hand-back"] {
        let scratch = Scratch::sqlite().await;
        let (live, folders) = tiny("");
        let (store, gate) = stalled(scratch.store(), true);
        // A two-second lease: a read slower than 2/3 s sends a pass to wait
        // a second before it looks again.
        let ttl = Duration::from_secs(2);
        let lifecycle = Lifecycle::new();
        let scheduler =
            scheduler(store, &live, &folders, NODE, ttl).with_lifecycle(lifecycle.clone());
        scheduler.connected_since(Instant::now() - ttl);
        gate.shut();
        let pass = tokio::spawn({
            let scheduler = scheduler.clone();
            async move { scheduler.claim_pass().await }
        });
        tokio::time::sleep(Duration::from_millis(800)).await;
        gate.open();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!pass.is_finished(), "{how}: waiting to look again");

        let handing_back = match how {
            "drain" => {
                assert!(lifecycle.drain());
                None
            }
            "by hand" => {
                assert!(lifecycle.set_drained(true));
                None
            }
            _ => Some(tokio::spawn({
                let scheduler = scheduler.clone();
                async move { scheduler.hand_back_within(Duration::from_millis(200)).await }
            })),
        };
        let taken = tokio::time::timeout(Duration::from_millis(400), pass)
            .await
            .expect("the pass ends at the drain")
            .unwrap()
            .unwrap();
        assert!(taken.is_empty(), "{how}");
        if let Some(handing_back) = handing_back {
            assert!(
                handing_back.await.unwrap(),
                "the hand-back waited for the pass"
            );
        }
        assert!(scheduler.hand_back_within(Duration::from_millis(200)).await);
    }
}

#[tokio::test]
async fn a_drain_during_a_claim_pass_claims_nothing_more() {
    // A drain for a stop, then one by hand.
    for by_hand in [false, true] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let (live, folders) = tiny("");
            let inner = scratch.store();
            let (store, gate) = stalled(Arc::clone(&inner), true);
            plant(inner.as_ref(), &live, &folders, "queued", None, None).await;
            let lifecycle = Lifecycle::new();
            let scheduler =
                scheduler(store, &live, &folders, NODE, LONG).with_lifecycle(lifecycle.clone());

            // The pass finds the task, and its read of it hangs.
            gate.hold_call("get_task");
            let pass = tokio::spawn({
                let scheduler = scheduler.clone();
                async move { scheduler.claim_pass().await }
            });
            assert!(until(Duration::from_secs(5), || gate.calls() >= 2).await);
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!pass.is_finished());
            if by_hand {
                assert!(lifecycle.set_drained(true));
            } else {
                assert!(lifecycle.drain());
            }
            let taken = tokio::time::timeout(Duration::from_millis(400), pass)
                .await
                .expect("the pass ends at the drain")
                .unwrap()
                .unwrap();
            assert!(taken.is_empty(), "{} by hand: {by_hand}", scratch.name());

            // Nothing claimed, nothing run, and the hand-back is free to go.
            gate.release_call();
            assert!(scheduler.runs().is_empty());
            assert!(nobodys(inner.as_ref(), "queued").await);
            assert!(scheduler.hand_back_within(Duration::from_millis(500)).await);
        })
        .await;
    }
}

#[tokio::test]
async fn a_node_drained_by_hand_takes_nothing_over_until_undrained() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(store.as_ref(), &live, &folders, "queued", None, None).await;
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, SHORT)
            .with_lifecycle(lifecycle.clone());

        assert!(lifecycle.set_drained(true));
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        let lookout = scheduler.spawn_takeover();
        tokio::time::sleep(SHORT * 2).await;
        assert!(scheduler.runs().is_empty(), "{}", scratch.name());
        assert!(nobodys(store.as_ref(), "queued").await);

        // Undrained, the loop takes it at a following tick.
        assert!(lifecycle.set_drained(false));
        let task = finished(store.as_ref(), "queued").await;
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(
            scratch.lease("queued").await.0.as_deref(),
            Some("node-a/process-1")
        );
        lookout.abort();
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_node_drained_by_hand_takes_back_only_its_own_pinned_tasks() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        // Handed back after a database hiccup while drained: an upload of
        // this node's, which nobody else can run. And a task any node may
        // run.
        plant(store.as_ref(), &live, &folders, "mine", None, Some(NODE)).await;
        plant(store.as_ref(), &live, &folders, "open", None, None).await;
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone());

        assert!(lifecycle.set_drained(true));
        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["mine"],
            "{}",
            scratch.name()
        );
        assert!(nobodys(store.as_ref(), "open").await, "taken while drained");
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_node_drained_by_hand_finds_its_own_pinned_task_behind_a_backlog() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        // More tasks any node may run than a pass reads pages of, all older
        // than this node's own upload.
        for i in 0..PAGE * PASS_PAGES {
            let id = format!("a{i:03}");
            plant(store.as_ref(), &live, &folders, &id, None, None).await;
        }
        plant(store.as_ref(), &live, &folders, "mine", None, Some(NODE)).await;
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone());

        assert!(lifecycle.set_drained(true));
        assert_eq!(
            scheduler.claim_pass().await.unwrap(),
            ["mine"],
            "{}",
            scratch.name()
        );
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_task_submitted_while_draining_still_runs() {
    // Draining for a stop, then drained by hand.
    for by_hand in [false, true] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let (live, folders) = tiny("");
            let store = scratch.store();
            let lifecycle = Lifecycle::new();
            let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
                .with_lifecycle(lifecycle.clone());
            if by_hand {
                assert!(lifecycle.set_drained(true));
            } else {
                assert!(lifecycle.drain());
            }
            let submitted =
                submitted(&scheduler, store.as_ref(), &live, &folders, "sent", true).await;

            scheduler.run_submitted("sent", submitted);
            let task = finished(store.as_ref(), "sent").await;
            assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
            idle(&scheduler).await;
            assert_eq!(scheduler.admission().in_flight(), 0);
        })
        .await;
    }
}

/// Stores the task `id` as a submission of this node does: claimed by it,
/// pinned to it when `pinned` (its input staged here), its place held.
/// Returns the claim to run it under.
async fn submitted(
    scheduler: &Scheduler, store: &dyn apollo_storage::store::Storage, live: &crate::live::Live,
    folders: &crate::testing::live::TinyFolders, id: &str, pinned: bool,
) -> Claim {
    let token = format!("{id}-claim");
    let lease = Lease::new(&token, NODE, PROCESS, LONG);
    let claimed_at = Instant::now();
    let pin = pinned.then_some(NODE);
    plant(store, live, folders, id, Some(&lease), pin).await;
    let admission = scheduler.admission();
    admission.hold(
        id,
        admission.admit_resumed(WorkClass::Interactive, &["vit".to_string()]),
    );
    Claim {
        token,
        claimed_at,
        pinned_here: pinned,
        deadline_in: None,
    }
}

#[tokio::test]
async fn a_draining_node_keeps_checking_its_contact_with_the_database() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let (store, gate) = stalled(scratch.store(), true);
    let lifecycle = Lifecycle::new();
    let scheduler =
        scheduler(store, &live, &folders, NODE, SHORT).with_lifecycle(lifecycle.clone());
    scheduler.connected_since(Instant::now() - SHORT);
    let lookout = scheduler.spawn_takeover();

    // Idle and draining, it has nothing to ask the database, yet it finds
    // out when it stops answering, and when it answers again.
    assert!(lifecycle.drain());
    gate.shut();
    assert!(
        until(Duration::from_secs(5), || !scheduler.settled()).await,
        "never noticed the database stopped answering"
    );
    gate.open();
    assert!(
        until(Duration::from_secs(5), || scheduler.settled()).await,
        "never noticed it answers again"
    );
    lookout.abort();
}

#[tokio::test]
async fn a_drain_hands_back_the_runs_not_started_and_waits_for_the_started_ones() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "started", None, None).await;
        let lifecycle = Lifecycle::new();
        let scheduler =
            scheduler(store, &live, &folders, NODE, LONG).with_lifecycle(lifecycle.clone());
        let admission = scheduler.admission().clone();
        // The started run waits at its first write.
        gate.hold_call("write_batch");
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["started"]);
        let started = scheduler.run_of("started").unwrap();
        assert!(until(Duration::from_secs(10), || started.started()).await);
        // A run that hasn't begun its task.
        let waiting = Lease::new("waiting", NODE, PROCESS, LONG);
        plant(
            inner.as_ref(),
            &live,
            &folders,
            "unstarted",
            Some(&waiting),
            None,
        )
        .await;
        admission.hold(
            "unstarted",
            admission.admit_resumed(WorkClass::Interactive, &["vit".to_string()]),
        );
        let unstarted = scheduler.register("unstarted", "waiting".into(), Instant::now(), false);
        assert_eq!(admission.in_flight(), 2);

        assert!(lifecycle.drain());
        let draining = tokio::spawn({
            let scheduler = scheduler.clone();
            async move { scheduler.drain(Some(LONG)).await }
        });
        assert!(until(Duration::from_secs(10), || unstarted.lease.lost()).await);
        assert_eq!(
            scratch.lease("unstarted").await.0,
            None,
            "{}",
            scratch.name()
        );
        assert_eq!(scratch.attempts("unstarted").await, 0);
        assert!(!started.lost(), "the started run goes on");
        assert_eq!(
            admission.in_flight(),
            1,
            "the handed-back places are given back"
        );
        drop(unstarted);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!draining.is_finished(), "waiting for the started run");

        gate.release_call();
        assert!(draining.await.unwrap(), "every run ended");
        let task = inner.get_task("started").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(admission.in_flight(), 0);
        assert!(!admission.release("unstarted"), "nothing left held");
    })
    .await;
}

#[tokio::test]
async fn a_drain_keeps_the_runs_not_started_whose_input_is_staged_here_and_hands_back_the_rest() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let lifecycle = Lifecycle::new();
        let scheduler =
            scheduler(store, &live, &folders, NODE, LONG).with_lifecycle(lifecycle.clone());
        // No run begins its task: each waits at its write of processing.
        gate.hold_call("set_task_state");
        // A pinned task a claim pass took, a submission that staged its
        // upload here, and one whose input another instance can read.
        plant(inner.as_ref(), &live, &folders, "claimed", None, Some(NODE)).await;
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["claimed"]);
        let pinned = submitted(&scheduler, inner.as_ref(), &live, &folders, "pinned", true).await;
        scheduler.run_submitted("pinned", pinned);
        let open = submitted(&scheduler, inner.as_ref(), &live, &folders, "open", false).await;
        scheduler.run_submitted("open", open);
        let runs: Vec<_> = ["claimed", "pinned", "open"]
            .iter()
            .map(|id| scheduler.run_of(id).unwrap())
            .collect();
        assert!(runs.iter().all(|run| !run.started()));

        assert!(lifecycle.drain());
        let draining = tokio::spawn({
            let scheduler = scheduler.clone();
            async move { scheduler.drain(Some(LONG)).await }
        });
        assert!(until(Duration::from_secs(10), || runs[2].lost()).await);
        assert_eq!(scratch.lease("open").await.0, None, "{}", scratch.name());
        assert!(!runs[0].lost(), "the claimed pinned run is kept");
        assert!(!runs[1].lost(), "the submitted pinned run is kept");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!draining.is_finished(), "waiting for the pinned runs");

        gate.release_call();
        assert!(draining.await.unwrap(), "every run ended");
        for id in ["claimed", "pinned"] {
            let task = inner.get_task(id).await.unwrap().unwrap();
            assert_eq!(
                task.state,
                TaskState::Completed,
                "{id} on {}",
                scratch.name()
            );
        }
        assert!(
            !inner
                .get_task("open")
                .await
                .unwrap()
                .unwrap()
                .state
                .is_terminal()
        );
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_drain_without_a_limit_hands_back_a_judge_that_waits_for_its_secret() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(JUDGED).into_shared();
        let store = scratch.store();
        watched_secret(Arc::clone(&store), "1").await;
        let policy = screened_by(&live, &["bert"]);
        // Its run waits before the drain begins, or gets there after it.
        for waits_first in [true, false] {
            let case = format!("{}, waits first: {waits_first}", scratch.name());
            let id = format!("judged-{waits_first}");
            let secret = watched_secret(Arc::clone(&store), "2").await;
            assert!(secret.1.problem().is_some());
            let lifecycle = Lifecycle::new();
            let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
                .with_lifecycle(lifecycle.clone());
            let scheduler = judging(scheduler, secret);
            let ours = Lease::new("submitted", NODE, PROCESS, LONG);
            plant_pinned_judge(store.as_ref(), &id, &policy, Some(&ours)).await;
            let registered = scheduler.register(&id, ours.token.into(), Instant::now(), false);
            let mut registered = Some(registered);
            if waits_first {
                drop(scheduler.spawn_run(registered.take().unwrap()));
                tokio::time::sleep(Duration::from_millis(200)).await;
                assert_eq!(scheduler.runs().len(), 1, "{case}");
            }
            assert!(lifecycle.drain());
            if let Some(registered) = registered {
                drop(scheduler.spawn_run(registered));
            }

            let drained = tokio::time::timeout(Duration::from_secs(30), scheduler.drain(None));
            assert!(drained.await.expect(&case), "{case}");
            let task = store.get_task(&id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Queued, "{case}");
            assert_eq!(scratch.lease(&id).await.0, None, "{case}");
            assert_eq!(scratch.attempts(&id).await, 0, "{case}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_judge_on_a_node_without_a_subject_secret_never_asks_for_a_slot_and_a_drain_hands_it_back()
 {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(JUDGED).into_shared();
        let store = scratch.store();
        let policy = screened_by(&live, &["bert"]);
        let lifecycle = Lifecycle::new();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG)
            .with_lifecycle(lifecycle.clone())
            .with_max_concurrent(1, 1);
        let slots = || scheduler.run_slots().snapshot().both();
        // With the only slot taken, a run that asks for one stays in line.
        let busy = scheduler.run_slots().acquire(WorkClass::Bulk).await;
        let ours = Lease::new("submitted", NODE, PROCESS, LONG);
        plant_pinned_judge(store.as_ref(), "judged", &policy, Some(&ours)).await;
        let registered = scheduler.register("judged", ours.token.into(), Instant::now(), false);

        drop(scheduler.spawn_run(registered));
        tokio::time::sleep(Duration::from_millis(500)).await;

        assert_eq!(scheduler.runs().len(), 1, "{}", scratch.name());
        assert_eq!(slots(), (1, 1, 0), "{}", scratch.name());
        drop(busy);
        assert!(lifecycle.drain());
        let drained = tokio::time::timeout(Duration::from_secs(30), scheduler.drain(None));
        assert!(drained.await.expect("the drain"), "{}", scratch.name());
        assert_eq!(slots(), (1, 0, 0), "{}", scratch.name());
        let task = store.get_task("judged").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Queued, "{}", scratch.name());
        assert_eq!(scratch.lease("judged").await.0, None, "{}", scratch.name());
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
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["slow"]);
        let run = scheduler.run_of("slow").unwrap();
        assert!(until(Duration::from_secs(10), || run.started()).await);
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

        // The stop hands the run back: no attempt counted, no place held.
        assert!(scheduler.hand_back_within(LONG).await);
        assert!(run.lost());
        assert_eq!(scratch.lease("slow").await.0, None);
        assert_eq!(scheduler.admission().in_flight(), 0);
        gate.release_call();
        idle(&scheduler).await;
        let next = Lease::new("next", OTHER_NODE, PROCESS, LONG);
        assert_eq!(
            inner
                .claim_task("slow", &next, ClaimMode::Open, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(0),
            "a hand-back is no crash"
        );
    })
    .await;
}

#[tokio::test]
async fn after_a_stop_a_submitted_task_is_handed_back_and_no_pass_claims() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        assert!(scheduler.hand_back_within(LONG).await);
        assert!(scheduler.closing());

        let claim = submitted(&scheduler, store.as_ref(), &live, &folders, "late", true).await;
        scheduler.run_submitted("late", claim);
        assert!(scheduler.run_of("late").is_none(), "not run");
        assert_eq!(
            scheduler.admission().in_flight(),
            0,
            "its place is given back"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while scratch.lease("late").await.0.is_some() {
            assert!(
                Instant::now() < deadline,
                "{}: never handed back",
                scratch.name()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        plant(store.as_ref(), &live, &folders, "queued", None, None).await;
        assert!(scheduler.claim_pass().await.unwrap().is_empty());
        assert_eq!(scratch.lease("queued").await.0, None);
    })
    .await;
}

#[tokio::test]
async fn a_stop_hands_back_only_its_own_claims_and_those_waiting_for_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let crashed = Lease::new("crashed", OTHER_NODE, "process-0", LONG);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "theirs",
            Some(&crashed),
            None,
        )
        .await;
        let mine = Lease::new("mine", NODE, PROCESS, LONG);
        plant(store.as_ref(), &live, &folders, "mine", Some(&mine), None).await;
        let stopped = Lease::new("stopped", NODE, PROCESS, LONG);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "stopped",
            Some(&stopped),
            None,
        )
        .await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let _run = scheduler.register("mine", "mine".into(), Instant::now(), false);
        // A run that ended for want of a renewal, its claim not handed back
        // yet.
        let ended = scheduler.register("stopped", "stopped".into(), Instant::now(), false);
        scheduler.hand_back_later(&ended.lease);
        drop(ended);

        assert!(scheduler.hand_back_within(LONG).await);

        // Its own were handed back: taking them counts no attempt.
        for id in ["mine", "stopped"] {
            let later = Lease::new("later", OTHER_NODE, PROCESS, LONG);
            assert_eq!(
                store
                    .claim_task(id, &later, ClaimMode::Force, GRACE)
                    .await
                    .unwrap()
                    .map(|claim| claim.attempts),
                Some(0),
                "{}: {id}",
                scratch.name()
            );
        }
        // Not this node's claim: still a crash's, so taking it counts one.
        let next = Lease::new("next", NODE, PROCESS, LONG);
        assert_eq!(
            store
                .claim_task("theirs", &next, ClaimMode::Force, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1)
        );
    })
    .await;
}

#[tokio::test]
async fn a_stop_on_a_stalled_database_gives_up_after_its_limit() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let mine = Lease::new("mine", NODE, PROCESS, LONG);
        plant(inner.as_ref(), &live, &folders, "mine", Some(&mine), None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        let _run = scheduler.register("mine", "mine".into(), Instant::now(), false);

        // The database stops answering as the node stops.
        gate.shut();
        let started = Instant::now();
        assert!(!scheduler.hand_back_within(Duration::from_millis(300)).await);
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(300) && took < Duration::from_secs(1),
            "{}: gave up after {took:?}",
            scratch.name()
        );

        // Not handed back: taking it over counts an attempt.
        gate.open();
        let later = Lease::new("later", OTHER_NODE, PROCESS, LONG);
        assert_eq!(
            inner
                .claim_task("mine", &later, ClaimMode::Force, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1)
        );
    })
    .await;
}

#[tokio::test]
async fn a_drain_on_a_stalled_database_still_ends_at_its_limit() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let waiting = Lease::new("waiting", NODE, PROCESS, LONG);
        plant(
            inner.as_ref(),
            &live,
            &folders,
            "unstarted",
            Some(&waiting),
            None,
        )
        .await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        let unstarted = scheduler.register("unstarted", "waiting".into(), Instant::now(), false);

        // The hand-back of the run not started waits on the database.
        gate.shut();
        let started = Instant::now();
        assert!(!scheduler.drain(Some(Duration::from_millis(300))).await);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{}: took {:?}",
            scratch.name(),
            started.elapsed()
        );
        assert!(!unstarted.lease.lost(), "not handed back");

        // The stop's hand-back does it once the database answers.
        gate.open();
        assert!(scheduler.hand_back_within(LONG).await);
        assert!(unstarted.lease.lost());
        assert_eq!(scratch.lease("unstarted").await.0, None);
    })
    .await;
}

#[tokio::test]
async fn on_a_database_only_this_process_uses_a_drain_waits_for_every_run() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let waiting = Lease::new("waiting", NODE, PROCESS, LONG);
    plant(
        store.as_ref(),
        &live,
        &folders,
        "unstarted",
        Some(&waiting),
        None,
    )
    .await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    let unstarted = scheduler.register("unstarted", "waiting".into(), Instant::now(), false);

    // Nobody else could take it: it is kept, and waited for.
    assert!(!scheduler.drain(Some(Duration::from_millis(200))).await);
    assert!(!unstarted.lease.lost());
    assert_eq!(
        scratch.lease("unstarted").await.0.as_deref(),
        Some("node-a/process-1")
    );
    drop(unstarted);
    assert!(scheduler.drain(Some(Duration::from_millis(200))).await);
}
