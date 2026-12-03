use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{ItemState, TaskState};

use crate::testing::{Fixture, config_in, wait_within};
use crate::{Engine, Submission};

#[tokio::test]
async fn a_run_without_confirmed_renewals_stops_within_its_lease() {
    let (f, gate) = Fixture::stalled(true).await;
    let (engine, sqlite) = (f.engine, f.storage);
    // The only slot is taken, so the item waits for it.
    let slot = engine.inner.gate.clone().acquire(0).await;
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    assert!(wait_within(Duration::from_secs(2), || engine.in_flight() == 1).await);
    // Renewals that answer keep it going past its first lease.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(engine.run_lost(&id), Some(false));

    // The database stops answering: the run goes on for a while, then stops
    // before its lease can lapse.
    gate.shut();
    let shut = Instant::now();
    let stopped = wait_within(Duration::from_secs(2), || {
        engine.in_flight() == 0 && engine.inner.runs.lock().unwrap().is_empty()
    })
    .await;
    let took = shut.elapsed();
    assert!(stopped, "the run never stopped");
    assert!(
        took >= Duration::from_millis(400) && took < Duration::from_secs(1),
        "stopped {took:?} after the database went away"
    );
    // It wrote nothing: the item wasn't cancelled.
    let stored = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(
        (stored.state, stored.items[0].state),
        (TaskState::Processing, ItemState::Queued)
    );
    // Its claim comes back once the database answers, not before.
    let grace = Duration::from_secs(10);
    let open = || async {
        sqlite
            .claimable_tasks(
                apollo_storage::ClaimMode::Open,
                engine.node(),
                &[],
                grace,
                None,
                10,
            )
            .await
            .unwrap()
            .iter()
            .any(|c| c.id == id)
    };
    assert!(!open().await, "handed back while the database was away");
    gate.open();
    let deadline = Instant::now() + Duration::from_secs(1);
    while !(open().await && engine.inner.unreleased.lock().unwrap().is_empty()) {
        assert!(Instant::now() < deadline, "the claim wasn't handed back");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Handed back: the next claim counts no attempt.
    let next = apollo_storage::Lease {
        token: "next",
        node: engine.node(),
        process: "p",
        ttl: Duration::from_secs(60),
    };
    assert_eq!(
        sqlite
            .claim_task(&id, &next, apollo_storage::ClaimMode::Open, grace)
            .await
            .unwrap(),
        Some(0)
    );
    drop(slot);
}

#[tokio::test]
async fn renewals_that_answer_keep_a_run_going() {
    let (f, _gate) = Fixture::stalled(true).await;
    let (engine, sqlite) = (f.engine, f.storage);
    let slot = engine.inner.gate.clone().acquire(0).await;
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    // Three leases on, renewals still confirm the claim.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(engine.run_lost(&id), Some(false));
    assert_eq!(engine.in_flight(), 1);

    // With the slot, the item runs to its end, as without leases.
    drop(slot);
    assert!(
        wait_within(Duration::from_secs(5), || {
            engine.in_flight() == 0 && engine.inner.runs.lock().unwrap().is_empty()
        })
        .await
    );
    let stored = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Failed, "local files are refused");
    let pending = sqlite.items_pending_webhook().await.unwrap();
    assert!(
        pending.iter().all(|p| p.task_id != id),
        "its finished webhook is left pending: {pending:?}"
    );
}

#[tokio::test]
async fn sqlite_runs_have_no_renewal_limit() {
    let (f, gate) = Fixture::stalled(false).await;
    let (engine, sqlite) = (f.engine, f.storage);
    let slot = engine.inner.gate.clone().acquire(0).await;
    let id = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap()
        .id;
    // Nothing renews a lease on SQLite, so an outage stops nothing.
    gate.shut();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(engine.run_lost(&id), Some(false));

    gate.open();
    drop(slot);
    assert!(
        wait_within(Duration::from_secs(5), || {
            engine.in_flight() == 0 && engine.inner.runs.lock().unwrap().is_empty()
        })
        .await
    );
    let stored = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Failed);
}

#[tokio::test]
async fn deadlines_come_five_sixths_into_the_lease() {
    let ms = Duration::from_millis;
    let ns = Duration::from_nanos;
    for (lease_secs, period, limit) in [
        (30, ms(10_000), ms(25_000)),
        (1, ns(333_333_333), ns(833_333_333)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(&dir, "");
        config.database.lease_secs = lease_secs;
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), storage, None).unwrap();
        let ttl = Duration::from_secs(lease_secs.into());
        assert_eq!(engine.unconfirmed_limit(), limit);
        // No run: a renewal period.
        assert_eq!(engine.next_deadline(), period);

        // The earliest deadline among the runs going.
        let fresh = engine.register("1", "t".into(), Instant::now()).unwrap();
        let left = engine.next_deadline();
        assert!(
            left <= limit && left > limit * 9 / 10,
            "{left:?} of {ttl:?}"
        );
        let late = engine
            .register("2", "t".into(), Instant::now() - ttl * 17 / 30)
            .unwrap();
        let left = engine.next_deadline();
        assert!(
            left <= ttl * 8 / 30 && left > ttl * 7 / 30,
            "{left:?} of {ttl:?}"
        );
        // Past it: due now.
        let lapsed = engine
            .register("3", "t".into(), Instant::now() - ttl * 4 / 3)
            .unwrap();
        assert_eq!(engine.next_deadline(), Duration::ZERO);
        // A confirmation moves a deadline on, never back.
        lapsed.ctl.confirm(Instant::now());
        late.ctl.confirm(Instant::now());
        assert!(engine.next_deadline() > limit * 9 / 10);
        lapsed.ctl.confirm(Instant::now() - ttl);
        assert!(engine.next_deadline() > limit * 9 / 10);
        drop((fresh, late, lapsed));
    }
}

#[tokio::test]
async fn a_run_claimed_late_stops_at_its_deadline() {
    // A one-second lease: the deadline is 5/6 of a second after the claim.
    let (f, gate) = Fixture::stalled(true).await;
    let engine = f.engine;
    gate.shut();
    // Its claim's write was slow: sent 700 ms ago.
    let run = engine
        .register(
            "slow",
            "t".into(),
            Instant::now() - Duration::from_millis(700),
        )
        .unwrap();
    let start = Instant::now();
    assert!(wait_within(Duration::from_millis(400), || run.ctl.lost()).await);
    let took = start.elapsed();
    // About 133 ms on: at its deadline, not a renewal (and its limit) later.
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_millis(300),
        "stopped {took:?} after registering"
    );
    assert!(
        engine
            .inner
            .unreleased
            .lock()
            .unwrap()
            .iter()
            .any(|h| h.task_id == "slow"),
        "kept to hand back"
    );
    gate.open();
}
