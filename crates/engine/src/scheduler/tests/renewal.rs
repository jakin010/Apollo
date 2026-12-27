//! Renewing claims, losing them, why a run was stopped, and runs whose
//! renewals aren't confirmed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::cancel::CancelToken;
use apollo_domain::place::Place;
use apollo_domain::task::{StepState, TaskState};
use apollo_storage::dto::Freed;
use apollo_storage::testing::PlantedLease;

use super::fixture::{
    LONG, NODE, PROCESS, finished, hold, idle, plant, result_states, scheduler, stalled, take_over,
    tiny, until,
};
use crate::scheduler::{HeldLease, StopCause};
use crate::testing::HeldLoad;
use crate::testing::config::CLASSIFY;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

fn lease() -> HeldLease {
    let freed = Freed::given_back(Place::Any);
    HeldLease::new("1", "t".into(), Instant::now(), freed, CancelToken::new())
}

#[test]
fn a_run_keeps_its_first_stop_cause_and_each_stop_fires_its_token() {
    use StopCause::{Cancelled, Lost};
    for (first, second) in [
        (Cancelled, Lost),
        (Lost, Cancelled),
        (Cancelled, Cancelled),
        (Lost, Lost),
    ] {
        let run = lease();
        assert_eq!(run.stop_cause(), None);
        assert!(!run.cancel.is_cancelled());
        assert!(run.stop(first));
        assert!(run.cancel.is_cancelled());
        assert!(!run.stop(second), "{second:?} after {first:?}");
        assert_eq!(run.stop_cause(), Some(first));
    }
    // A claim lost after a cancel is lost all the same.
    let run = lease();
    run.stop(Cancelled);
    assert!(run.lose());
    assert!(run.lost());
    assert_eq!(run.stop_cause(), Some(Cancelled));
}

#[tokio::test]
async fn a_stop_ends_the_waits_for_it_begun_before_and_after() {
    let run = lease();
    let mut before = std::pin::pin!(run.stopped());
    assert!(futures::poll!(&mut before).is_pending());
    run.stop(StopCause::Cancelled);
    tokio::time::timeout(LONG, before)
        .await
        .expect("the stop wakes the wait");
    assert!(futures::poll!(std::pin::pin!(run.stopped())).is_ready());
}

#[tokio::test]
async fn renewal_extends_held_leases() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let ttl = Duration::from_secs(1);
        let lease = PlantedLease::new("held", NODE, PROCESS, ttl);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "renewed",
            Some(&lease),
            None,
        )
        .await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, ttl);
        let run = scheduler.hold_claim("renewed", "held", Instant::now());
        let renewal = scheduler.claims().spawn_renewal();

        // Two and a half leases on, the lease still runs.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(
            scratch.lease("renewed").await,
            (Some("main:node-a/process-1".to_string()), true),
            "{}",
            scratch.name()
        );
        assert!(run.lease.renewed());
        assert!(run.lease.confirmed().elapsed() < ttl / 2);
        renewal.abort();

        // Without renewals it runs out.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!scratch.lease("renewed").await.1);
    })
    .await;
}

#[tokio::test]
async fn a_lost_lease_stops_its_run_and_no_further_write_lands() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "taken", None, None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        // The run's first write waits.
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["taken"]);
        let run = scheduler.run_of("taken").expect("the run");
        assert_eq!(scheduler.admission().in_flight(), 1);
        let writes = || {
            gate.lines()
                .iter()
                .any(|line| line.starts_with("write_batch"))
        };
        assert!(
            until(Duration::from_secs(30), writes).await,
            "the run never wrote"
        );

        take_over(scratch, "taken").await;
        scheduler.claims().renew().await;
        assert!(run.lost(), "{}", scratch.name());
        assert!(run.cancel.is_cancelled());

        gate.release_call();
        idle(&scheduler).await;
        assert!(
            result_states(inner.as_ref(), "taken").await.is_empty(),
            "a write of the lost run landed"
        );
        let task = inner.get_task("taken").await.unwrap().unwrap();
        assert!(!task.state.is_terminal(), "finished by the lost run");
        assert_eq!(
            scratch.lease("taken").await.0.as_deref(),
            Some("main:node-b/process-1")
        );
        assert!(
            scheduler.claims().waiting_to_give_back().is_empty(),
            "a lost claim is not given back"
        );
    })
    .await;
}

#[tokio::test]
async fn a_run_cancelled_and_then_lost_ends_as_lost_and_writes_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), true);
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        // A run that finishes its task never goes idle.
        gate.hold_call("finish_task");
        // Each run waits at its first read until it was stopped.
        let begins = async |id: &str| {
            gate.hold_also("get_task");
            plant(inner.as_ref(), &live, &folders, id, None, None).await;
            assert_eq!(scheduler.pass().await, [id]);
            scheduler.run_of(id).expect("the run")
        };

        // Lost before the run sees that it was cancelled: no finish is tried.
        let run = begins("at-once").await;
        take_over(scratch, "at-once").await;
        assert!(run.stop(StopCause::Cancelled));
        assert!(run.lose());
        gate.release_only("get_task");
        idle(&scheduler).await;

        // Lost while the cancelled run finishes its task: the finish doesn't
        // land.
        let run = begins("finishing").await;
        assert!(run.stop(StopCause::Cancelled));
        gate.release_only("get_task");
        let finishes = || gate.lines().iter().any(|line| line == "finish_task");
        assert!(
            until(Duration::from_secs(30), finishes).await,
            "the cancelled run never finished its task"
        );
        take_over(scratch, "finishing").await;
        scheduler.claims().renew().await;
        assert!(run.lost());
        assert_eq!(run.stop_cause(), Some(StopCause::Cancelled));
        gate.release_call();
        idle(&scheduler).await;

        for id in ["at-once", "finishing"] {
            let task = inner.get_task(id).await.unwrap().unwrap();
            let held = TaskState::Processing;
            assert_eq!(task.state, held, "{id} on {}", scratch.name());
            assert!(result_states(inner.as_ref(), id).await.is_empty());
            assert_eq!(
                scratch.lease(id).await.0.as_deref(),
                Some("main:node-b/process-1")
            );
        }
        assert!(scheduler.claims().waiting_to_give_back().is_empty());
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_claim_lost_while_the_run_waits_for_a_load_ends_the_run_before_the_load() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let held = HeldLoad::new("vit");
        let hook: LoadHook = Arc::new(held.hook());
        let (live, folders) = TinyLive::with_load_hook(CLASSIFY, &hook).into_shared();
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "loading", None, None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        assert_eq!(scheduler.pass().await, ["loading"]);
        assert!(
            until(Duration::from_secs(30), || held.held() == 1).await,
            "the run never waited for the load"
        );

        take_over(scratch, "loading").await;
        // A run that finishes its task never goes idle.
        gate.hold_call("finish_task");
        scheduler.claims().renew().await;
        idle(&scheduler).await;
        held.release();
        // The running mark, written while the claim held, is the last write.
        assert_eq!(
            result_states(inner.as_ref(), "loading").await,
            [("vit".to_string(), StepState::Running)].into(),
            "{}",
            scratch.name()
        );
        let task = inner.get_task("loading").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Processing);
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_cancel_through_another_instance_finishes_the_run_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        plant(inner.as_ref(), &live, &folders, "cancelled", None, None).await;
        let scheduler = scheduler(store, &live, &folders, NODE, LONG);
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["cancelled"]);
        let run = scheduler.run_of("cancelled").expect("the run");

        assert!(inner.request_cancel("cancelled").await.unwrap().is_stored());
        scheduler.claims().renew().await;
        assert!(run.cancel.is_cancelled());
        assert!(!run.lost());
        gate.release_call();
        let task = finished(inner.as_ref(), "cancelled").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn deadlines_come_five_sixths_into_the_lease() {
    let ms = Duration::from_millis;
    let ns = Duration::from_nanos;
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    for (ttl, period, limit) in [
        (Duration::from_secs(30), ms(10_000), ms(25_000)),
        (Duration::from_secs(1), ns(333_333_333), ns(833_333_333)),
    ] {
        let scheduler = scheduler(scratch.store(), &live, &folders, NODE, ttl);
        assert_eq!(scheduler.claims().unconfirmed_limit(), limit);
        // No run: a renewal period.
        assert_eq!(scheduler.claims().next_deadline(), period);

        // The earliest deadline among the runs renewed.
        let fresh = scheduler.hold_claim("1", "t", Instant::now());
        let left = scheduler.claims().next_deadline();
        assert!(
            left <= limit && left > limit * 9 / 10,
            "{left:?} of {ttl:?}"
        );
        let late = scheduler.hold_claim("2", "t", Instant::now() - ttl * 17 / 30);
        let left = scheduler.claims().next_deadline();
        assert!(
            left <= ttl * 8 / 30 && left > ttl * 7 / 30,
            "{left:?} of {ttl:?}"
        );
        // Past it: due now.
        let lapsed = scheduler.hold_claim("3", "t", Instant::now() - ttl * 4 / 3);
        assert_eq!(scheduler.claims().next_deadline(), Duration::ZERO);
        // A confirmation moves a deadline on, never back.
        lapsed.lease.confirm(Instant::now());
        late.lease.confirm(Instant::now());
        assert!(scheduler.claims().next_deadline() > limit * 9 / 10);
        lapsed.lease.confirm(Instant::now() - ttl);
        assert!(scheduler.claims().next_deadline() > limit * 9 / 10);
        drop((fresh, late, lapsed));
        assert!(
            scheduler.runs().is_empty(),
            "dropping a registration unregisters it"
        );
    }
}

#[tokio::test]
async fn a_run_without_confirmed_renewals_lapses_within_its_lease_and_is_given_back() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), true);
    let ttl = Duration::from_secs(1);
    let lease = PlantedLease::new("held", NODE, PROCESS, ttl);
    plant(
        inner.as_ref(),
        &live,
        &folders,
        "outage",
        Some(&lease),
        None,
    )
    .await;
    let scheduler = scheduler(store, &live, &folders, NODE, ttl);
    let run = scheduler.hold_claim("outage", "held", Instant::now());
    let renewal = scheduler.claims().spawn_renewal();
    // Renewals that answer keep it renewed past its first lease.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(run.lease.renewed());

    // The database stops answering: the run is renewed for a while, then
    // stops being renewed before its lease can lapse.
    gate.shut();
    let shut = Instant::now();
    assert!(until(Duration::from_secs(2), || run.lease.lapsed()).await);
    let took = shut.elapsed();
    assert!(
        took >= Duration::from_millis(400) && took < Duration::from_secs(1),
        "lapsed {took:?} after the database went away"
    );
    assert!(
        !run.lease.cancel.is_cancelled(),
        "a lapsed run writes no cancel"
    );
    assert_eq!(scheduler.claims().waiting_to_give_back().len(), 1);
    let waits = async || {
        let task = inner.get_task("outage").await.unwrap().unwrap();
        task.state == TaskState::Queued
    };
    assert!(!waits().await, "given back while the database was away");

    gate.open();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !(waits().await && scheduler.claims().waiting_to_give_back().is_empty()) {
        assert!(Instant::now() < deadline, "the claim wasn't given back");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let attempts = hold(inner.as_ref(), "outage", "next").await;
    assert_eq!(attempts, Some(0), "a give-back is no crash");
    renewal.abort();
}

#[tokio::test]
async fn a_run_held_late_lapses_at_its_deadline() {
    // A one-second lease: the deadline is 5/6 of a second after the claim.
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let (store, gate) = stalled(scratch.store(), true);
    let scheduler = scheduler(store, &live, &folders, NODE, Duration::from_secs(1));
    let renewal = scheduler.claims().spawn_renewal();
    gate.shut();
    // Its claim's write was slow: sent 700 ms ago.
    let run = scheduler.hold_claim("slow", "t", Instant::now() - Duration::from_millis(700));
    let start = Instant::now();
    assert!(until(Duration::from_millis(400), || run.lease.lapsed()).await);
    let took = start.elapsed();
    // About 133 ms on: at its deadline, not a renewal (and its limit) later.
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_millis(300),
        "lapsed {took:?} after registering"
    );
    assert!(
        scheduler
            .claims()
            .waiting_to_give_back()
            .iter()
            .any(|h| h.task_id == "slow"),
        "kept to give back"
    );
    renewal.abort();
    gate.open();
}

#[tokio::test]
async fn sqlite_runs_have_no_renewal_deadline() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let (store, gate) = stalled(scratch.store(), false);
    let scheduler = scheduler(store, &live, &folders, NODE, Duration::from_secs(1));
    let run = scheduler.hold_claim("local", "t", Instant::now());
    let renewal = scheduler.claims().spawn_renewal();
    // Nothing takes a claim over on SQLite, so an outage stops nothing.
    gate.shut();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(run.lease.renewed());
    assert!(scheduler.claims().waiting_to_give_back().is_empty());
    renewal.abort();
    gate.open();
}
