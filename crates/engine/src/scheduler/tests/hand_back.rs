//! Handing claims back: for another instance at once, with no attempt
//! counted, and with the places in the admission given back.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::task::{StepState, WorkClass};
use apollo_storage::{ClaimMode, Lease};

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, idle, plant, result_states, scheduler, stalled, tiny, until,
};
use crate::testing::stalled::StallGate;
use crate::testing::store::Scratch;

#[tokio::test]
async fn a_hand_back_frees_the_task_for_another_instance_without_counting_an_attempt() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "handed", None, None).await;
        let leaving = scheduler(store, &live, &folders, NODE, LONG);
        gate.hold_call("write_batch");
        assert_eq!(leaving.claim_pass().await.unwrap(), ["handed"]);
        let run = leaving.run_of("handed").expect("the run");
        assert_eq!(leaving.admission().in_flight(), 1);
        // The run waits at its first write.
        quiet(&gate).await;

        assert_eq!(leaving.hand_back_all().await, 1, "{}", scratch.name());
        assert!(run.lost(), "the run stops");
        assert_eq!(
            leaving.admission().in_flight(),
            0,
            "its places are given back"
        );
        assert!(leaving.to_hand_back().is_empty());

        // Claimable at once by a claim of the tasks nobody holds, and the
        // claim counts no attempt. The other instance only claims it, so
        // anything stored after comes from the stopped run.
        let next = Lease::new("next", OTHER_NODE, PROCESS, LONG);
        assert_eq!(
            inner
                .claim_task("handed", &next, ClaimMode::Open, Duration::from_secs(600))
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(0),
            "a hand-back is no crash"
        );

        // The stopped run's writes land nowhere.
        gate.release_call();
        idle(&leaving).await;
        assert!(result_states(inner.as_ref(), "handed").await.is_empty());
        assert_eq!(
            scratch.lease("handed").await.0.as_deref(),
            Some("node-b/process-1")
        );
        assert_eq!(leaving.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_graceful_hand_back_stops_its_runs_only_once_their_claims_are_handed_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "stopping", None, None).await;
        let leaving = scheduler(store, &live, &folders, NODE, LONG);
        // The run waits at its first write, just before its step runs.
        gate.hold_call("write_batch");
        gate.hold_also("release_claims");
        assert_eq!(leaving.claim_pass().await.unwrap(), ["stopping"]);
        let calls = quiet(&gate).await;

        // The hand-back waits on its release while the step runs.
        let handing = tokio::spawn({
            let leaving = leaving.clone();
            async move { leaving.hand_back_all().await }
        });
        assert!(until(Duration::from_secs(10), || gate.calls() > calls).await);
        gate.release_only("write_batch");
        idle(&leaving).await;
        gate.release_call();
        handing.await.unwrap();

        let states = result_states(inner.as_ref(), "stopping").await;
        assert!(
            !states.values().any(|state| *state == StepState::Cancelled),
            "no step was cancelled while the claim held: {states:?} ({})",
            scratch.name()
        );
    })
    .await;
}

/// The calls made to `gate`'s store once no more come for a while.
async fn quiet(gate: &StallGate) -> usize {
    let mut calls = gate.calls();
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = gate.calls();
        if now == calls {
            return calls;
        }
        calls = now;
    }
}

#[tokio::test]
async fn a_lapsed_run_gives_back_its_places_and_stops_once_its_claim_is_handed_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let held = Lease::new("held", NODE, PROCESS, LONG);
        plant(store.as_ref(), &live, &folders, "lapsed", Some(&held), None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let admission = scheduler.admission().clone();
        admission.hold(
            "lapsed",
            admission.admit_resumed(WorkClass::Interactive, &["vit".to_string()]),
        );
        let run = scheduler.register("lapsed", "held".into(), Instant::now(), false);

        // Its renewals went unconfirmed for too long.
        assert!(run.lease.lapse());
        scheduler.hand_back_later(&run.lease);
        assert_eq!(admission.in_flight(), 0, "{}", scratch.name());
        assert!(
            !run.lease.cancel.is_cancelled(),
            "it runs on until the hand-back lands"
        );

        scheduler.hand_back().await;
        assert!(run.lease.lost());
        assert!(run.lease.cancel.is_cancelled());
        assert_eq!(scratch.lease("lapsed").await.0, None);
    })
    .await;
}

#[tokio::test]
async fn a_hand_back_leaves_a_claim_taken_over_meanwhile() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let held = Lease::new("held", NODE, PROCESS, LONG);
        plant(store.as_ref(), &live, &folders, "moved", Some(&held), None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let run = scheduler.register("moved", "held".into(), Instant::now(), false);
        scheduler.hand_back_later(&run.lease);
        let other = Lease::new("other", OTHER_NODE, PROCESS, LONG);
        store
            .claim_task("moved", &other, ClaimMode::Force, Duration::from_secs(600))
            .await
            .unwrap()
            .unwrap();

        scheduler.hand_back().await;
        assert!(scheduler.to_hand_back().is_empty());
        assert_eq!(
            scratch.lease("moved").await.0.as_deref(),
            Some("node-b/process-1"),
            "{}",
            scratch.name()
        );
    })
    .await;
}
