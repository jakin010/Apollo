use std::time::Duration;

use tokio::time::Instant;

use super::contact::ContactState;
use super::load_snapshot::weight;
use super::sampler::{HYSTERESIS, Overload, clears_below, smooth};
use super::{BulkLoad, Contact, Inputs, LoadSnapshot, Sampler};
use crate::dto::{Database, JudgeStatus};
use crate::judge::JudgeState;

const SEC: Duration = Duration::from_secs(1);

fn inputs(in_flight: usize, max_pending: usize) -> Inputs {
    Inputs {
        in_flight,
        max_pending,
        slots: (4, 0, 0),
        bulk: BulkLoad::default(),
        memory: None,
        degraded_at: 0.9,
        contact: None,
        models: Vec::new(),
        judges: Vec::new(),
        generation: 1,
        restart_required: Vec::new(),
    }
}

#[test]
fn utilization_comes_from_the_queue_or_memory_and_falls_back_to_the_slots() {
    // The queue, or memory, whichever is higher.
    assert_eq!(inputs(3, 12).raw(), 0.25);
    let memory = Inputs {
        memory: Some(0.6),
        ..inputs(3, 12)
    };
    assert_eq!(memory.raw(), 0.6);
    // No max_pending: busy and waiting slots over all slots.
    let slots = Inputs {
        slots: (4, 2, 1),
        ..inputs(40, 0)
    };
    assert_eq!(slots.raw(), 0.75);
    let memory = Inputs {
        memory: Some(0.9),
        ..slots
    };
    assert_eq!(memory.raw(), 0.9);
    // With a limit too, what waits counts beside what runs here.
    let waiting = Inputs {
        slots: (4, 3, 6),
        ..inputs(3, 12)
    };
    assert_eq!(waiting.raw(), 0.75);
    let snapshot = Sampler::default().sample(waiting, Instant::now());
    assert_eq!(
        (snapshot.in_flight, snapshot.slots_waiting, snapshot.free()),
        (3, 6, Some(3))
    );
    // More work than the limit is still 1.
    assert_eq!(smooth(inputs(30, 12).raw(), 0.0, SEC), 1.0);
    let snapshot = Sampler::default().sample(inputs(30, 12), Instant::now());
    assert_eq!((snapshot.utilization, snapshot.free()), (1.0, Some(0)));
    // No limit, no free count.
    let snapshot = Sampler::default().sample(inputs(30, 0), Instant::now());
    assert_eq!(snapshot.free(), None);
}

/// `inputs` on an instance full of bulk work and judges.
fn with_bulk(inputs: Inputs) -> Inputs {
    let judge = JudgeStatus {
        name: "profiles".into(),
        state: JudgeState::Ready,
        policy_revision: None,
        warnings: Vec::new(),
        queued: 60,
        unfinished: 64,
        max_queued: 64,
        running: 4,
        done: 20,
        failed: 5,
        cancelled: 1,
        deadline_misses: 3,
    };
    Inputs {
        bulk: BulkLoad {
            in_flight: 4,
            waiting: 9,
            max_pending: 9,
            slots_busy: 4,
            slots_waiting: 69,
        },
        judges: vec![judge],
        ..inputs
    }
}

#[test]
fn bulk_work_and_judges_change_neither_the_utilization_nor_the_weight() {
    let start = Instant::now();
    // `(in flight, max_pending, slots)`: by the queue, then by the slots.
    for (in_flight, max_pending, slots, utilization, weight) in [
        (0, 12, (4, 0, 0), 0.0, 100),
        (3, 12, (4, 3, 0), 0.25, 75),
        (4, 12, (4, 4, 8), 1.0, 1),
        (0, 0, (4, 0, 0), 0.0, 100),
        (1, 0, (4, 1, 0), 0.25, 75),
        (4, 0, (4, 2, 2), 1.0, 1),
    ] {
        let read = || Inputs {
            slots,
            ..inputs(in_flight, max_pending)
        };
        assert_eq!(read().raw(), utilization);
        assert_eq!(with_bulk(read()).raw(), utilization);
        let (mut alone, mut beside_bulk) = (Sampler::default(), Sampler::default());
        let load = beside_bulk.sample(with_bulk(read()), start);
        assert_eq!((load.utilization, load.weight(true)), (utilization, weight));
        assert_eq!(load.utilization, alone.sample(read(), start).utilization);
        // And as it falls again, while the bulk work stays.
        let idle = || inputs(0, max_pending);
        let falling = beside_bulk.sample(with_bulk(idle()), start + SEC);
        let expected = alone.sample(idle(), start + SEC);
        assert_eq!(falling.utilization, expected.utilization);
        assert_eq!(falling.weight(true), expected.weight(true));
        assert_eq!(falling.overloaded, expected.overloaded);
    }
}

#[test]
fn memory_near_the_cap_lowers_the_weight_while_all_work_is_bulk() {
    for max_pending in [12, 0] {
        let full = Inputs {
            memory: Some(0.95),
            ..with_bulk(inputs(0, max_pending))
        };
        let load = Sampler::default().sample(full, Instant::now());
        assert_eq!((load.utilization, load.weight(true)), (0.95, 5));
        assert!(load.overloaded);
    }
}

#[test]
fn utilization_rises_at_once_and_falls_over_5_s() {
    assert_eq!(smooth(0.8, 0.2, SEC), 0.8);
    let after = |secs: u64| smooth(0.0, 1.0, Duration::from_secs(secs));
    assert!((after(5) - (-1.0f64).exp()).abs() < 1e-12, "{}", after(5));
    assert!((after(1) - (-0.2f64).exp()).abs() < 1e-12, "{}", after(1));
    // A lower reading than the decayed one doesn't pull it down faster.
    assert_eq!(smooth(0.1, 1.0, Duration::from_secs(5)), after(5));
    assert_eq!(smooth(0.3, 1.0, Duration::from_secs(60)), 0.3);
}

#[test]
fn the_sampler_rises_at_once_and_falls_over_its_samples() {
    let start = Instant::now();
    let mut sampler = Sampler::default();
    assert_eq!(sampler.sample(inputs(0, 10), start).utilization, 0.0);
    assert_eq!(
        sampler.sample(inputs(8, 10), start + SEC).utilization,
        0.8,
        "the next sample has it"
    );
    let u = sampler.sample(inputs(0, 10), start + 6 * SEC).utilization;
    assert!((u - 0.8 * (-1.0f64).exp()).abs() < 1e-9, "{u}");
    let last = start + 36 * SEC;
    let snapshot = sampler.sample(inputs(0, 10), last);
    assert!(snapshot.utilization < 0.01);
    assert_eq!(snapshot.sampled_at, Some(last));
}

#[test]
fn the_weight_goes_in_steps_of_5_down_to_1() {
    assert_eq!(weight(0.0), 100);
    assert_eq!(weight(0.024), 100);
    assert_eq!(weight(0.026), 95);
    assert_eq!(weight(0.42), 60);
    assert_eq!(weight(0.974), 5);
    assert_eq!(weight(0.976), 1);
    assert_eq!(weight(1.0), 1);
    let snapshot = LoadSnapshot {
        utilization: 0.42,
        ..LoadSnapshot::default()
    };
    assert_eq!((snapshot.weight(true), snapshot.weight(false)), (60, 0));
    let stale = LoadSnapshot {
        database: Database::Stale {
            last_contact: std::time::Instant::now(),
        },
        ..snapshot
    };
    assert_eq!((stale.weight(true), stale.weight(false)), (1, 0));
    assert_eq!(stale.degraded(), ["database"]);
}

#[test]
fn strict_readiness_is_readiness_with_the_database_in_touch() {
    let last_contact = std::time::Instant::now();
    for (database, in_touch) in [
        (Database::NotShared, true),
        (Database::Ok { last_contact }, true),
        (Database::Stale { last_contact }, false),
    ] {
        let snapshot = LoadSnapshot {
            database,
            ..LoadSnapshot::default()
        };
        assert_eq!(snapshot.ready_strict(true), in_touch, "{database:?}");
        assert!(!snapshot.ready_strict(false), "{database:?}");
    }
}

#[test]
fn degraded_load_has_hysteresis_and_holds_each_state_10_s() {
    let t0 = Instant::now();
    let at = |secs: u64| t0 + Duration::from_secs(secs);
    let mut load = Overload::default();
    assert!(!load.step(0.89, 0.9, at(0)));
    // The first change comes at once.
    assert!(load.step(0.9, 0.9, at(1)));
    // Within 10 s of turning on: still on, however low it goes.
    assert!(load.step(0.5, 0.9, at(5)));
    // Below the threshold but not 0.15 below: still on.
    assert!(load.step(0.76, 0.9, at(11)));
    assert!(!load.step(0.74, 0.9, at(12)));
    // Off for at least 10 s, however high it goes.
    assert!(!load.step(1.0, 0.9, at(20)));
    assert!(load.step(1.0, 0.9, at(22)));
    // A low threshold still clears, at half of it.
    let mut low = Overload::default();
    assert!(low.step(0.1, 0.1, at(0)));
    assert!(low.step(0.06, 0.1, at(10)));
    assert!(!low.step(0.04, 0.1, at(10)));
    assert_eq!(clears_below(0.9), 0.9 - HYSTERESIS);
    assert_eq!(clears_below(0.2), 0.1);
}

#[test]
fn the_database_goes_stale_and_is_ok_again_after_a_third_of_a_lease() {
    let lease = Duration::from_secs(30);
    let t0 = std::time::Instant::now();
    let at = |secs: u64| t0 + Duration::from_secs(secs);
    let contact = |since: Option<u64>, last_ok: u64| Contact {
        connected_since: since.map(at),
        last_ok: at(last_ok),
        lease,
    };
    let mut state = ContactState::default();
    assert_eq!(state.step(contact(Some(0), 0), at(1)).name(), "ok");
    // A failure: stale once it has lasted 5 s.
    assert_eq!(state.step(contact(None, 10), at(12)).name(), "ok");
    assert_eq!(state.step(contact(None, 10), at(16)).name(), "ok");
    assert_eq!(
        state.step(contact(None, 10), at(17)),
        Database::Stale {
            last_contact: at(10)
        }
    );
    // Back in touch: ok only after a third of the lease.
    assert_eq!(state.step(contact(Some(20), 20), at(20)).name(), "stale");
    assert_eq!(state.step(contact(Some(20), 29), at(29)).name(), "stale");
    assert_eq!(state.step(contact(Some(20), 30), at(30)).name(), "ok");

    // A short failure doesn't count.
    let mut state = ContactState::default();
    assert_eq!(state.step(contact(None, 0), at(1)).name(), "ok");
    assert_eq!(state.step(contact(None, 0), at(4)).name(), "ok");
    assert_eq!(state.step(contact(Some(5), 5), at(5)).name(), "ok");
    assert_eq!(state.step(contact(None, 5), at(8)).name(), "ok");

    // Calls that hang (none fails yet): stale after two leases.
    let mut state = ContactState::default();
    assert_eq!(state.step(contact(Some(0), 0), at(59)).name(), "ok");
    assert_eq!(state.step(contact(Some(0), 0), at(60)).name(), "stale");
    // In touch all along, but no answer since: not ok yet.
    assert_eq!(state.step(contact(Some(0), 0), at(70)).name(), "stale");
    assert_eq!(state.step(contact(Some(0), 70), at(71)).name(), "ok");
}
