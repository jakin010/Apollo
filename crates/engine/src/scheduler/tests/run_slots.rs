//! The run slots: which class may have the next one, reserving one, and holding
//! one alone.

use apollo_domain::task::WorkClass::{self, Bulk, Interactive};

use crate::scheduler::run_slots::RunSlots;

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
        let case = format!("{total} slots, {bulk_running} bulk");
        let slots = RunSlots::new(total, cap);
        let _bulk: Vec<_> = (0..bulk_running).map(|_| slots.taken_for(Bulk)).collect();
        let mut others: Vec<_> = (bulk_running..total)
            .map(|_| slots.taken_for(Interactive))
            .collect();
        assert!(slots.reserve().is_none(), "{case}");

        others.pop();
        let slot = slots.reserve().expect("a slot is free");
        let next = |waiting: &[WorkClass]| {
            let mut classes = slot.classes().into_iter();
            classes.find(|class| waiting.contains(class))
        };
        assert_eq!(next(&[]), None, "{case}");
        assert_eq!(next(&[Interactive]), interactive, "{case}");
        assert_eq!(next(&[Bulk]), bulk, "{case}");
        assert_eq!(next(&[Bulk, Interactive]), both, "{case}");
    }
}

#[test]
fn bulk_never_holds_more_than_its_cap_and_takes_no_slot_from_interactive_work() {
    let slots = RunSlots::new(20, 10);
    let mut bulk: Vec<_> = (0..10).map(|_| slots.taken_for(Bulk)).collect();
    assert!(slots.reserve().unwrap().into_slot(Bulk).is_err());

    let _interactive: Vec<_> = (0..10).map(|_| slots.taken_for(Interactive)).collect();
    assert_eq!(slots.snapshot().both(), (20, 20));
    bulk.pop();
    bulk.push(slots.taken_for(Bulk));
    assert_eq!(slots.snapshot().bulk, 10);
    assert!(slots.reserve().is_none());
}

#[tokio::test]
async fn a_run_that_panics_gives_its_slot_back() {
    let slots = RunSlots::new(2, 1);
    for class in [Interactive, Bulk] {
        let slot = slots.taken_for(class);
        let run = tokio::spawn(async move {
            let _slot = slot;
            panic!("the run fails");
        });
        assert!(run.await.unwrap_err().is_panic());
        assert_eq!(slots.snapshot().both(), (2, 0));
    }
    // The bulk count came back too.
    drop(slots.taken_for(Bulk));
}

#[test]
fn a_reserved_slot_is_nobody_elses_until_it_is_given_back() {
    let slots = RunSlots::new(1, 1);
    let reserved = slots.reserve().unwrap();
    assert!(slots.reserve().is_none());
    assert_eq!(slots.snapshot().both(), (1, 0));
    drop(reserved);

    // Held, then given back for the next task, then put back.
    let held = slots.taken_for(Bulk);
    assert_eq!(slots.snapshot().bulk, 1);
    let reserved = held.into_reserved();
    assert_eq!(slots.snapshot().both(), (1, 0));
    assert!(slots.reserve().is_none());
    reserved.put_back();
    assert!(slots.reserve().is_some());
}

#[test]
fn a_reserved_slot_isnt_for_bulk_once_a_submit_took_its_last_one() {
    let slots = RunSlots::new(4, 1);
    let reserved = slots.reserve().unwrap();
    assert_eq!(reserved.classes(), [Bulk, Interactive]);
    let submitted = slots.taken_for(Bulk);
    let reserved = reserved.into_slot(Bulk).err().expect("bulk is at its cap");
    assert_eq!(reserved.classes(), [Interactive]);
    let held = reserved.into_slot(Interactive).ok().unwrap();
    assert_eq!(slots.snapshot().both(), (4, 2));
    drop((held, submitted));
    assert_eq!(slots.snapshot().both(), (4, 0));
}

#[test]
fn a_slot_held_alone_keeps_all_others_free_and_unused() {
    for class in [Interactive, Bulk] {
        let slots = RunSlots::new(4, 2);
        let alone = slots.reserve().unwrap().into_slot_alone(class);
        let alone = alone.ok().expect("nothing else is held");
        assert!(slots.reserve().is_none());
        assert_eq!(slots.snapshot().both(), (4, 1));
        drop(alone);
        assert!(slots.reserve().is_some());
    }
}

#[test]
fn a_task_that_runs_alone_waits_for_every_slot_held_or_reserved() {
    let slots = RunSlots::new(4, 2);
    let submitted = slots.taken_for(Interactive);
    let looking = slots.reserve().unwrap();
    let wait = slots.reserve().unwrap().into_slot_alone(Bulk);
    let wait = wait.err().expect("others hold slots");
    // Nobody gets one meanwhile, so it ends.
    assert!(slots.reserve().is_none());
    drop(submitted);
    let wait = wait.reserve().err().expect("one is reserved");
    drop(looking);
    assert!(slots.reserve().is_none());
    let reserved = wait.reserve().ok().expect("nothing is held");
    assert!(slots.reserve().is_none());
    let alone = reserved.into_slot_alone(Bulk).ok().unwrap();
    assert!(slots.reserve().is_none());
    drop(alone);

    // One that needn't wait any more lets the others go on.
    let submitted = slots.taken_for(Interactive);
    let wait = slots.reserve().unwrap().into_slot_alone(Bulk).err();
    assert!(slots.reserve().is_none());
    drop(wait);
    assert!(slots.reserve().is_some());
    drop(submitted);

    // So does one whose slot goes to other work or back.
    let wait = |slots: &RunSlots| {
        let submitted = slots.taken_for(Interactive);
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
    assert_eq!(slots.snapshot().both(), (4, 0));
}

#[test]
fn a_slot_goes_back_to_waiting_alone_without_opening_the_others() {
    let slots = RunSlots::new(4, 2);
    let alone = slots.reserve().unwrap().into_slot_alone(Bulk).ok().unwrap();
    // Its task wasn't taken.
    let reserved = alone.into_reserved();
    assert!(slots.reserve().is_none());
    let wait = reserved.into_wait();
    assert!(slots.reserve().is_none());
    assert_eq!(slots.snapshot().both(), (4, 0));
    let again = wait.reserve().ok().expect("nothing is held").into_wait();
    assert!(slots.reserve().is_none());
    drop(again);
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
    drop(slots.taken_for(Interactive));
    assert!(futures::poll!(&mut freed).is_ready());
    // Also one that came free while nobody waited.
    drop(slots.taken_for(Interactive));
    slots.freed().await;
}

#[test]
fn unlimited_slots_cap_neither_class() {
    let slots = RunSlots::unlimited();
    let _held: Vec<_> = (0..500)
        .flat_map(|_| [slots.taken_for(Bulk), slots.taken_for(Interactive)])
        .collect();
    assert_eq!(slots.snapshot().both().1, 1000);
}

#[test]
fn a_snapshot_shows_the_slots_held_by_each_class() {
    let slots = RunSlots::new(4, 1);
    let bulk = slots.taken_for(Bulk);
    let _interactive = [slots.taken_for(Interactive), slots.taken_for(Interactive)];
    let _looking = slots.reserve();
    let counts = slots.snapshot();
    assert_eq!((counts.total, counts.interactive, counts.bulk), (4, 2, 1));
    drop(bulk);
    assert_eq!(slots.snapshot().bulk, 0);
}
