//! The line of each work class for a run slot.

use std::sync::{Arc, Barrier};

use apollo_domain::task::WorkClass::{self, Bulk, Interactive};
use tokio::sync::oneshot;

use crate::scheduler::run_slots::{RunSlot, RunSlots, Waiter};

impl RunSlots {
    /// A slot that is free at once.
    fn take(&self, class: WorkClass) -> RunSlot {
        self.join(class).slot.try_recv().expect("a slot is free")
    }
}

impl Waiter {
    /// Its slot, if it was handed one.
    fn handed(&mut self) -> Option<RunSlot> {
        self.slot.try_recv().ok()
    }
}

#[tokio::test]
async fn a_run_past_the_slots_waits_counted_until_one_is_given_back() {
    let slots = RunSlots::new(1, 1);
    let first = slots.acquire(Interactive).await;
    assert_eq!(slots.snapshot().both(), (1, 1, 0));

    let waiter = {
        let slots = slots.clone();
        tokio::spawn(async move {
            drop(slots.acquire(Interactive).await);
        })
    };
    while slots.snapshot().both() != (1, 1, 1) {
        tokio::task::yield_now().await;
    }
    drop(first);
    waiter.await.unwrap();
    assert_eq!(slots.snapshot().both(), (1, 0, 0));
}

#[tokio::test]
async fn a_cancel_ends_the_wait_for_a_slot_and_leaves_the_slot_free() {
    for class in [Interactive, Bulk] {
        let slots = RunSlots::new(1, 1);
        let held = slots.acquire(class).await;
        let (cancel, cancelled) = oneshot::channel::<()>();
        let waiter = {
            let slots = slots.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = cancelled => true,
                    _ = slots.acquire(class) => false,
                }
            })
        };
        while slots.snapshot().both() != (1, 1, 1) {
            tokio::task::yield_now().await;
        }
        cancel.send(()).unwrap();
        assert!(waiter.await.unwrap());
        assert_eq!(slots.snapshot().both(), (1, 1, 0));
        drop(held);
        assert_eq!(slots.snapshot().both(), (1, 0, 0));
    }
}

#[test]
fn the_next_slot_goes_to_the_class_the_table_says() {
    // Slots, their bulk cap, the bulk runs left when one slot comes
    // free, and who gets it when only interactive work, only bulk work
    // and both wait.
    let table = [
        (1, 1, 0, [Some(Interactive), Some(Bulk), Some(Interactive)]),
        (2, 1, 0, [Some(Interactive), Some(Bulk), Some(Bulk)]),
        (2, 1, 1, [Some(Interactive), None, Some(Interactive)]),
        (20, 10, 0, [Some(Interactive), Some(Bulk), Some(Bulk)]),
        (
            20,
            10,
            1,
            [Some(Interactive), Some(Bulk), Some(Interactive)],
        ),
        (
            20,
            10,
            9,
            [Some(Interactive), Some(Bulk), Some(Interactive)],
        ),
        (20, 10, 10, [Some(Interactive), None, Some(Interactive)]),
    ];
    for (total, cap, bulk_running, [interactive, bulk, both]) in table {
        for (waiting, expected) in [
            (&[][..], None),
            (&[Interactive][..], interactive),
            (&[Bulk][..], bulk),
            (&[Bulk, Interactive][..], both),
        ] {
            let case = format!("{total} slots, {bulk_running} bulk, waiting {waiting:?}");
            let slots = RunSlots::new(total, cap);
            let _bulk: Vec<_> = (0..bulk_running).map(|_| slots.take(Bulk)).collect();
            let mut others: Vec<_> = (bulk_running..total)
                .map(|_| slots.take(Interactive))
                .collect();
            let mut waiters: Vec<_> = waiting.iter().map(|&class| slots.join(class)).collect();
            // Every slot is held: nobody gets one yet.
            assert!(waiters.iter_mut().all(|w| w.handed().is_none()), "{case}");

            others.pop();
            // Whoever looks for work itself gets it by the same rule.
            if waiting.is_empty() {
                let slot = slots.reserve().expect("a slot is free");
                let next = |waiting: &[WorkClass]| {
                    let mut classes = slot.classes().into_iter();
                    classes.find(|class| waiting.contains(class))
                };
                let case = format!("{total} slots, {bulk_running} bulk");
                assert_eq!(next(&[Interactive]), interactive, "{case}");
                assert_eq!(next(&[Bulk]), bulk, "{case}");
                assert_eq!(next(&[Bulk, Interactive]), both, "{case}");
            }
            let handed: Vec<_> = waiters.iter_mut().filter_map(Waiter::handed).collect();
            let classes: Vec<_> = handed.iter().map(|slot| slot.class).collect();
            assert_eq!(classes, Vec::from_iter(expected), "{case}");
        }
    }
}

#[test]
fn a_single_slot_that_bulk_gives_back_goes_to_interactive_first() {
    let slots = RunSlots::new(1, 1);
    let running = slots.take(Bulk);
    let mut bulk = slots.join(Bulk);
    let mut interactive = [slots.join(Interactive), slots.join(Interactive)];
    drop(running);
    for waiter in &mut interactive {
        assert!(bulk.handed().is_none());
        drop(waiter.handed().unwrap());
    }
    assert!(bulk.handed().is_some());
}

#[test]
fn bulk_gets_the_next_of_two_slots_while_interactive_work_always_waits() {
    let slots = RunSlots::new(2, 1);
    let running = slots.take(Interactive);
    let _other = slots.take(Interactive);
    let mut interactive = slots.join(Interactive);
    let mut bulk = [slots.join(Bulk), slots.join(Bulk)];

    drop(running);
    let first = bulk[0].handed().expect("bulk goes next");
    assert!(interactive.handed().is_none());
    // It gave the slot back, so again no bulk runs and one waits.
    drop(first);
    assert!(bulk[1].handed().is_some());
    // With no bulk waiting, the slot is interactive's.
    assert!(interactive.handed().is_some());
}

#[test]
fn bulk_never_holds_more_than_its_cap_and_takes_no_slot_from_interactive_work() {
    let slots = RunSlots::new(20, 10);
    let mut bulk: Vec<_> = (0..30).map(|_| slots.join(Bulk)).collect();
    let mut held: Vec<_> = bulk.iter_mut().filter_map(Waiter::handed).collect();
    assert_eq!(held.len(), 10);
    assert_eq!(slots.snapshot().both(), (20, 10, 20));

    let _interactive: Vec<_> = (0..10).map(|_| slots.take(Interactive)).collect();
    assert_eq!(slots.snapshot().both(), (20, 20, 20));
    held.pop();
    held.extend(bulk.iter_mut().filter_map(Waiter::handed));
    assert_eq!(held.len(), 10);
    assert_eq!(slots.snapshot().both(), (20, 20, 19));
}

#[test]
fn a_class_gets_its_slots_in_the_order_it_asked_leaving_out_who_left() {
    for class in [Interactive, Bulk] {
        let slots = RunSlots::new(1, 1);
        let mut held = slots.take(class);
        let mut waiters: Vec<_> = (0..5).map(|_| slots.join(class)).collect();
        assert_eq!(slots.snapshot().both(), (1, 1, 5));
        // One leaves from the middle, one from the front.
        waiters.remove(2);
        waiters.remove(0);
        assert_eq!(slots.snapshot().both(), (1, 1, 3));
        while !waiters.is_empty() {
            drop(held);
            held = waiters.remove(0).handed().expect("the first in line");
            assert!(waiters.iter_mut().all(|w| w.handed().is_none()));
        }
        drop(held);
        assert_eq!(slots.snapshot().both(), (1, 0, 0));
    }
}

#[test]
fn a_slot_given_to_a_waiter_that_went_away_goes_to_the_next() {
    // Gone before the slot is sent: the send fails.
    let slots = RunSlots::new(1, 1);
    let held = slots.take(Interactive);
    let mut gone = slots.join(Interactive);
    let mut next = slots.join(Bulk);
    gone.slot.close();
    drop(held);
    assert!(next.handed().is_some());
    assert_eq!(slots.snapshot().both(), (1, 0, 0));

    // Gone after it was sent, before it was taken.
    let held = slots.take(Interactive);
    let gone = slots.join(Interactive);
    let mut next = slots.join(Bulk);
    drop(held);
    assert!(next.handed().is_none());
    drop(gone);
    assert!(next.handed().is_some());
    assert_eq!(slots.snapshot().both(), (1, 0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiter_dropped_as_its_slot_is_granted_loses_no_slot() {
    let slots = RunSlots::new(1, 1);
    for round in 0..2000 {
        let class = if round % 2 == 0 { Interactive } else { Bulk };
        let held = slots.take(class);
        let mut leaving = Box::pin({
            let slots = slots.clone();
            async move { slots.acquire(class).await }
        });
        assert!(futures::poll!(&mut leaving).is_pending());
        let mut staying = slots.join(class);

        let together = Arc::new(Barrier::new(2));
        let other = Arc::clone(&together);
        let left = tokio::task::spawn_blocking(move || {
            other.wait();
            drop(leaving);
        });
        let given = tokio::task::spawn_blocking(move || {
            together.wait();
            drop(held);
        });
        left.await.unwrap();
        given.await.unwrap();
        assert!(staying.handed().is_some(), "round {round}");
        assert_eq!(slots.snapshot().both(), (1, 0, 0), "round {round}");
    }
}

#[tokio::test]
async fn a_run_that_panics_gives_its_slot_back() {
    let slots = RunSlots::new(2, 1);
    for class in [Interactive, Bulk] {
        let slot = slots.take(class);
        let run = tokio::spawn(async move {
            let _slot = slot;
            panic!("the run fails");
        });
        assert!(run.await.unwrap_err().is_panic());
        assert_eq!(slots.snapshot().both(), (2, 0, 0));
    }
    // The bulk count came back too.
    drop(slots.take(Bulk));
}

#[test]
fn a_reserved_slot_is_nobody_elses_until_it_is_given_back() {
    let slots = RunSlots::new(1, 1);
    let reserved = slots.reserve().unwrap();
    assert!(slots.reserve().is_none());
    let mut waiter = slots.join(Interactive);
    assert!(waiter.handed().is_none());
    assert_eq!(slots.snapshot().both(), (1, 0, 1));
    drop(reserved);
    let held = waiter.handed().expect("the slot came free");
    assert!(slots.reserve().is_none());
    drop((held, waiter));

    // Held, then given back for the next task, then put back.
    let held = slots.reserve().unwrap().into_slot(Bulk).ok().unwrap();
    assert_eq!(slots.snapshot().bulk.busy, 1);
    let reserved = held.into_reserved();
    assert_eq!(slots.snapshot().both(), (1, 0, 0));
    assert!(slots.reserve().is_none());
    let mut waiter = slots.join(Bulk);
    reserved.put_back();
    assert!(waiter.handed().is_some());
    assert!(slots.reserve().is_some());
}

#[test]
fn a_slot_given_back_from_bulk_goes_to_the_bulk_work_that_waited_for_the_cap() {
    let slots = RunSlots::new(4, 1);
    let held = slots.reserve().unwrap().into_slot(Bulk).ok().unwrap();
    let mut bulk = slots.join(Bulk);
    assert!(bulk.handed().is_none());
    let _reserved = held.into_reserved();
    assert!(bulk.handed().is_some());
}

#[test]
fn a_reserved_slot_isnt_for_bulk_once_a_submit_took_its_last_one() {
    let slots = RunSlots::new(4, 1);
    let reserved = slots.reserve().unwrap();
    assert_eq!(reserved.classes(), [Bulk, Interactive]);
    let submitted = slots.take(Bulk);
    let reserved = reserved.into_slot(Bulk).err().expect("bulk is at its cap");
    assert_eq!(reserved.classes(), [Interactive]);
    let held = reserved.into_slot(Interactive).ok().unwrap();
    assert_eq!(slots.snapshot().both(), (4, 2, 0));
    drop((held, submitted));
    assert_eq!(slots.snapshot().both(), (4, 0, 0));
}

#[test]
fn a_slot_held_alone_keeps_all_others_free_and_unused() {
    for class in [Interactive, Bulk] {
        let slots = RunSlots::new(4, 2);
        let alone = slots.reserve().unwrap().into_slot_alone(class);
        let alone = alone.ok().expect("nothing else is held");
        assert!(slots.reserve().is_none());
        let mut waiters = [slots.join(Interactive), slots.join(Bulk)];
        assert!(waiters.iter_mut().all(|w| w.handed().is_none()));
        assert_eq!(slots.snapshot().both(), (4, 1, 2));
        drop(alone);
        assert!(waiters.iter_mut().all(|w| w.handed().is_some()));
        assert!(slots.reserve().is_some());
    }
}

#[test]
fn a_task_that_runs_alone_waits_for_every_slot_held_or_reserved() {
    let slots = RunSlots::new(4, 2);
    let submitted = slots.take(Interactive);
    let looking = slots.reserve().unwrap();
    let wait = slots.reserve().unwrap().into_slot_alone(Bulk);
    let wait = wait.err().expect("others hold slots");
    // Nobody gets one meanwhile, so it ends.
    let mut waiter = slots.join(Interactive);
    assert!(waiter.handed().is_none() && slots.reserve().is_none());
    drop(submitted);
    let wait = wait.reserve().err().expect("one is reserved");
    drop(looking);
    assert!(waiter.handed().is_none());
    let reserved = wait.reserve().ok().expect("nothing is held");
    assert!(waiter.handed().is_none() && slots.reserve().is_none());
    let alone = reserved.into_slot_alone(Bulk).ok().unwrap();
    assert!(waiter.handed().is_none());
    drop(alone);
    assert!(waiter.handed().is_some());

    // One that needn't wait any more lets the others go on.
    let submitted = slots.take(Interactive);
    let wait = slots
        .reserve()
        .unwrap()
        .into_slot_alone(Bulk)
        .err()
        .unwrap();
    let mut waiter = slots.join(Interactive);
    drop(wait);
    assert!(waiter.handed().is_some());
    drop(submitted);

    // So does one whose slot goes to other work or back.
    let wait = |slots: &RunSlots| {
        let submitted = slots.take(Interactive);
        let wait = slots.reserve().unwrap().into_slot_alone(Bulk).err();
        drop(submitted);
        wait.unwrap().reserve().ok().unwrap()
    };
    let held = wait(&slots).into_slot(Interactive).ok().unwrap();
    assert!(slots.reserve().is_some());
    drop(held);
    wait(&slots).put_back();
    assert!(slots.reserve().is_some());
    drop(wait(&slots));
    assert!(slots.reserve().is_some());
    assert_eq!(slots.snapshot().both(), (4, 0, 0));
}

#[test]
fn a_slot_goes_back_to_waiting_alone_without_opening_the_others() {
    let slots = RunSlots::new(4, 2);
    let alone = slots.reserve().unwrap().into_slot_alone(Bulk).ok().unwrap();
    let mut waiter = slots.join(Interactive);
    // Its task wasn't taken.
    let reserved = alone.into_reserved();
    assert!(waiter.handed().is_none());
    let wait = reserved.into_wait();
    assert!(waiter.handed().is_none() && slots.reserve().is_none());
    assert_eq!(slots.snapshot().both(), (4, 0, 1));
    let again = wait.reserve().ok().expect("nothing is held").into_wait();
    assert!(waiter.handed().is_none());
    drop(again);
    assert!(waiter.handed().is_some());
    assert!(slots.reserve().is_some());

    // A slot that nobody was alone in.
    let wait = slots.reserve().unwrap().into_wait();
    assert!(slots.reserve().is_none());
    drop(wait);
    assert!(slots.reserve().is_some());
}

#[tokio::test]
async fn a_freed_slot_wakes_whoever_looks_for_work_but_one_put_back_doesnt() {
    let slots = RunSlots::new(1, 1);
    let mut freed = Box::pin(slots.freed());
    assert!(futures::poll!(&mut freed).is_pending());
    slots.reserve().unwrap().put_back();
    assert!(futures::poll!(&mut freed).is_pending());
    drop(slots.take(Interactive));
    assert!(futures::poll!(&mut freed).is_ready());
    // Also one that came free while nobody waited.
    drop(slots.take(Interactive));
    slots.freed().await;
}

#[test]
fn unlimited_slots_cap_neither_class() {
    let slots = RunSlots::unlimited();
    let _held: Vec<_> = (0..500)
        .flat_map(|_| [slots.take(Bulk), slots.take(Interactive)])
        .collect();
    assert_eq!(slots.snapshot().both().1, 1000);
}

#[test]
fn a_snapshot_shows_the_slots_held_and_awaited_by_each_class() {
    let slots = RunSlots::new(3, 1);
    let bulk = slots.take(Bulk);
    let _interactive = [slots.take(Interactive), slots.take(Interactive)];
    let _bulk_line = slots.join(Bulk);
    let _interactive_line = [(); 3].map(|()| slots.join(Interactive));
    let counts = slots.snapshot();
    assert_eq!(counts.total, 3);
    assert_eq!(
        (counts.interactive.busy, counts.interactive.waiting),
        (2, 3)
    );
    assert_eq!((counts.bulk.busy, counts.bulk.waiting), (1, 1));
    assert_eq!(counts.both(), (3, 3, 4));
    drop(bulk);
}
