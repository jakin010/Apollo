//! Giving claims back: for another main at once, with no attempt counted.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::task::{StepState, TaskState};
use apollo_storage::dto::Freed;
use apollo_storage::testing::PlantedLease;

use super::fixture::{
    LONG, NODE, PROCESS, finished, hold, idle, image_submission, plant, result_states, scheduler,
    stalled, submit_and_scheduler, take_over, tiny, until,
};
use crate::submit::ClassifySubmission;
use crate::testing::stalled::StallGate;
use crate::testing::store::Scratch;

#[tokio::test]
async fn a_give_back_frees_the_task_for_another_main_without_counting_an_attempt() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "handed", None, None).await;
        let leaving = scheduler(store, &live, &folders, NODE, LONG);
        gate.hold_call("write_batch");
        assert_eq!(leaving.pass().await, ["handed"]);
        let run = leaving.run_of("handed").expect("the run");
        assert_eq!(leaving.admission().in_flight(), 1);
        // The run waits at its first write.
        quiet(&gate).await;

        assert_eq!(
            leaving.claims().give_back_all().await,
            Some(1),
            "{}",
            scratch.name()
        );
        assert!(run.lost(), "the run stops");
        assert!(leaving.claims().waiting_to_give_back().is_empty());

        // Another main takes it at once, and the give-back counts no attempt.
        // It only holds it, so anything stored after comes from the stopped
        // run.
        let attempts = hold(inner.as_ref(), "handed", "next").await;
        assert_eq!(attempts, Some(0), "a give-back is no crash");

        // The stopped run's writes land nowhere.
        gate.release_call();
        idle(&leaving).await;
        assert!(result_states(inner.as_ref(), "handed").await.is_empty());
        assert_eq!(
            scratch.lease("handed").await.0.as_deref(),
            Some("main:node-b/process-1")
        );
        assert_eq!(leaving.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_give_back_stops_the_runs_only_once_their_claims_are_given_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "stopping", None, None).await;
        let leaving = scheduler(store, &live, &folders, NODE, LONG);
        // The run waits at its first write, just before its step runs.
        gate.hold_call("write_batch");
        gate.hold_also("free");
        assert_eq!(leaving.pass().await, ["stopping"]);
        let calls = quiet(&gate).await;

        // The give-back waits on its free while the step runs.
        let giving = tokio::spawn({
            let leaving = leaving.clone();
            async move { leaving.claims().give_back_all().await }
        });
        assert!(until(Duration::from_secs(10), || gate.calls() > calls).await);
        gate.release_only("write_batch");
        idle(&leaving).await;
        gate.release_call();
        giving.await.unwrap();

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
async fn a_lapsed_run_stops_once_its_claim_is_given_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let held = PlantedLease::new("held", NODE, PROCESS, LONG);
        plant(store.as_ref(), &live, &folders, "lapsed", Some(&held), None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let run = scheduler.begun("lapsed", "held");

        // Its renewals went unconfirmed for too long.
        assert!(run.held.lease.lapse());
        scheduler.claims().give_back_later(&run.held.lease);
        assert!(
            !run.held.lease.cancel.is_cancelled(),
            "it runs on until the give-back lands"
        );

        scheduler.claims().give_back().await;
        assert!(run.held.lease.lost());
        assert!(run.held.lease.cancel.is_cancelled());
        assert_eq!(scratch.lease("lapsed").await.0, None);
    })
    .await;
}

#[tokio::test]
async fn a_give_back_leaves_a_claim_taken_over_meanwhile() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let held = PlantedLease::new("held", NODE, PROCESS, LONG);
        plant(store.as_ref(), &live, &folders, "moved", Some(&held), None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let run = scheduler.begun("moved", "held");
        scheduler.claims().give_back_later(&run.held.lease);
        take_over(scratch, "moved").await;

        scheduler.claims().give_back().await;
        assert!(scheduler.claims().waiting_to_give_back().is_empty());
        assert_eq!(
            scratch.lease("moved").await.0.as_deref(),
            Some("main:node-b/process-1"),
            "{}",
            scratch.name()
        );
    })
    .await;
}

#[tokio::test]
async fn a_store_without_an_answer_is_awaited_anew_while_the_database_is_silent() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let ttl = Duration::from_secs(2);
        let scheduler = scheduler(store, &live, &folders, NODE, ttl);
        let claims = scheduler.claims();
        let began = Instant::now();
        for id in ["first", "second"] {
            claims.give_back_unanswered(id, id.into(), Freed::given_back(Place::Any));
        }
        tokio::time::sleep(ttl * 3 / 4).await;
        // The one it asks for gets no answer, and it asks for no other.
        gate.fail_call("free", 0, 1);
        claims.give_back().await;
        let silent = Instant::now();
        tokio::time::sleep((ttl * 5 / 4).saturating_sub(began.elapsed())).await;
        claims.give_back().await;
        assert!(silent.elapsed() < ttl, "{name}: too slow to tell");
        assert_eq!(claims.waiting_to_give_back().len(), 2, "{name}");

        // They land late.
        for id in ["first", "second"] {
            let lease = PlantedLease::new(id, NODE, PROCESS, LONG);
            plant(inner.as_ref(), &live, &folders, id, Some(&lease), None).await;
        }
        claims.give_back().await;
        assert!(claims.waiting_to_give_back().is_empty(), "{name}");
        for id in ["first", "second"] {
            assert_eq!(
                hold(inner.as_ref(), id, "next").await,
                Some(0),
                "{name}: {id}"
            );
        }

        // One that never lands is given up a claim's length later.
        claims.give_back_unanswered("never", "never".into(), Freed::given_back(Place::Any));
        claims.give_back().await;
        assert_eq!(claims.waiting_to_give_back().len(), 1, "{name}");
        tokio::time::sleep(ttl).await;
        claims.give_back().await;
        assert!(claims.waiting_to_give_back().is_empty(), "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_submitted_task_that_landed_without_an_answer_is_given_back_and_runs_with_its_upload() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (live, _folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let (submit, scheduler) = submit_and_scheduler(&store, &live);
        let submission = ClassifySubmission {
            request_id: Some("r".into()),
            ..image_submission(&submit).await
        };
        gate.lose_answer_of_store();
        let lost = submit.classify(&live, submission, None).await;
        assert!(
            matches!(&lost, Err(e) if e.is_storage_unanswered()),
            "{name}: {lost:?}"
        );
        let landed = inner.task_by_request(None, "r").await.unwrap();
        let id = landed.expect("the task landed").task_id;
        let task = inner.get_task(&id).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Processing, "{name}");

        scheduler.claims().give_back().await;
        assert_eq!(scratch.lease(&id).await.0, None, "{name}");
        assert_eq!(scheduler.pass().await, [id.as_str()], "{name}");
        let task = finished(inner.as_ref(), &id).await;
        assert_eq!(task.state, TaskState::Completed, "{name}: {task:?}");
        assert_eq!(scratch.attempts(&id).await, 0, "{name}: no crash");
        idle(&scheduler).await;
    })
    .await;
}
