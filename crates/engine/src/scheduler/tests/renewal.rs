//! Renewing claims, losing them, and runs whose renewals aren't confirmed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::task::TaskState;
use apollo_storage::{ClaimMode, ClaimQuery, Lease};

use super::fixture::{
    LONG, NODE, OTHER_NODE, PROCESS, finished, idle, plant, result_states, scheduler, stalled,
    tiny, until,
};
use crate::testing::store::Scratch;

#[tokio::test]
async fn renewal_extends_held_leases() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let ttl = Duration::from_secs(1);
        let lease = Lease::new("held", NODE, PROCESS, ttl);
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
        let run = scheduler.register("renewed", "held".into(), Instant::now(), false);
        let renewal = scheduler.spawn_renewal();

        // Two and a half leases on, the lease still runs.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(
            scratch.lease("renewed").await,
            (Some("node-a/process-1".to_string()), true),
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
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["taken"]);
        let run = scheduler.run_of("taken").expect("the run");
        assert_eq!(scheduler.admission().in_flight(), 1);
        // The pass's 4 calls, then the run's: it reads the task, marks it
        // processing, reads its revision, input and results, and writes.
        assert!(
            until(Duration::from_secs(30), || gate.calls() >= 10).await,
            "the run never wrote"
        );

        // Another instance takes it over.
        let other = Lease::new("other", OTHER_NODE, PROCESS, LONG);
        let grace = Duration::from_secs(600);
        assert!(
            inner
                .claim_task("taken", &other, ClaimMode::Force, grace)
                .await
                .unwrap()
                .is_some()
        );
        scheduler.renew().await;
        assert!(run.lost(), "{}", scratch.name());
        assert!(run.cancel.is_cancelled());
        assert_eq!(
            scheduler.admission().in_flight(),
            0,
            "its places are given back"
        );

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
            Some("node-b/process-1")
        );
        assert!(
            scheduler.to_hand_back().is_empty(),
            "a lost claim is not handed back"
        );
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
        assert_eq!(scheduler.claim_pass().await.unwrap(), ["cancelled"]);
        let run = scheduler.run_of("cancelled").expect("the run");

        assert!(inner.request_cancel("cancelled").await.unwrap());
        scheduler.renew().await;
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
        assert_eq!(scheduler.unconfirmed_limit(), limit);
        // No run: a renewal period.
        assert_eq!(scheduler.next_deadline(), period);

        // The earliest deadline among the runs renewed.
        let fresh = scheduler.register("1", "t".into(), Instant::now(), false);
        let left = scheduler.next_deadline();
        assert!(
            left <= limit && left > limit * 9 / 10,
            "{left:?} of {ttl:?}"
        );
        let late = scheduler.register("2", "t".into(), Instant::now() - ttl * 17 / 30, false);
        let left = scheduler.next_deadline();
        assert!(
            left <= ttl * 8 / 30 && left > ttl * 7 / 30,
            "{left:?} of {ttl:?}"
        );
        // Past it: due now.
        let lapsed = scheduler.register("3", "t".into(), Instant::now() - ttl * 4 / 3, false);
        assert_eq!(scheduler.next_deadline(), Duration::ZERO);
        // A confirmation moves a deadline on, never back.
        lapsed.lease.confirm(Instant::now());
        late.lease.confirm(Instant::now());
        assert!(scheduler.next_deadline() > limit * 9 / 10);
        lapsed.lease.confirm(Instant::now() - ttl);
        assert!(scheduler.next_deadline() > limit * 9 / 10);
        drop((fresh, late, lapsed));
        assert!(
            scheduler.runs().is_empty(),
            "dropping a registration unregisters it"
        );
    }
}

#[tokio::test]
async fn a_run_without_confirmed_renewals_lapses_within_its_lease_and_is_handed_back() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), true);
    let ttl = Duration::from_secs(1);
    let lease = Lease::new("held", NODE, PROCESS, ttl);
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
    let run = scheduler.register("outage", "held".into(), Instant::now(), false);
    let renewal = scheduler.spawn_renewal();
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
    assert_eq!(scheduler.to_hand_back().len(), 1);
    // Not handed back while the database is away.
    let grace = Duration::from_secs(10);
    let open = async || {
        inner
            .claimable_tasks(&ClaimQuery::new(ClaimMode::Open, NODE, grace, 10))
            .await
            .unwrap()
            .iter()
            .any(|c| c.id == "outage")
    };
    assert!(!open().await, "handed back while the database was away");

    gate.open();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !(open().await && scheduler.to_hand_back().is_empty()) {
        assert!(Instant::now() < deadline, "the claim wasn't handed back");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Handed back: the next claim counts no attempt.
    let next = Lease::new("next", OTHER_NODE, PROCESS, LONG);
    assert_eq!(
        inner
            .claim_task("outage", &next, ClaimMode::Open, grace)
            .await
            .unwrap()
            .map(|claim| claim.attempts),
        Some(0)
    );
    renewal.abort();
}

#[tokio::test]
async fn a_run_claimed_late_lapses_at_its_deadline() {
    // A one-second lease: the deadline is 5/6 of a second after the claim.
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let (store, gate) = stalled(scratch.store(), true);
    let scheduler = scheduler(store, &live, &folders, NODE, Duration::from_secs(1));
    let renewal = scheduler.spawn_renewal();
    gate.shut();
    // Its claim's write was slow: sent 700 ms ago.
    let run = scheduler.register(
        "slow",
        "t".into(),
        Instant::now() - Duration::from_millis(700),
        false,
    );
    let start = Instant::now();
    assert!(until(Duration::from_millis(400), || run.lease.lapsed()).await);
    let took = start.elapsed();
    // About 133 ms on: at its deadline, not a renewal (and its limit) later.
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_millis(300),
        "lapsed {took:?} after registering"
    );
    assert!(
        scheduler.to_hand_back().iter().any(|h| h.task_id == "slow"),
        "kept to hand back"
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
    let run = scheduler.register("local", "t".into(), Instant::now(), false);
    let renewal = scheduler.spawn_renewal();
    // Nothing takes a claim over on SQLite, so an outage stops nothing.
    gate.shut();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(run.lease.renewed());
    assert!(scheduler.to_hand_back().is_empty());
    renewal.abort();
    gate.open();
}
