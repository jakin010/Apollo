//! Which task a free slot gets, and what becomes of its slot.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::task::TaskState;
use apollo_domain::task::WorkClass::{Bulk, Interactive};
use tokio::time::timeout;
use tracing::Level;

use super::fixture::{Can, Main, SECOND, Waits, row, taken_elsewhere};
use crate::scheduler::tests::fixture::{LONG, NODE, OTHER_NODE, until};
use crate::testing::Logs;
use crate::testing::store::Scratch;

#[tokio::test]
async fn a_free_slot_takes_own_work_first_then_interactive_then_the_oldest() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let own = Place::Only(NODE.parse().unwrap());
        let other = Place::Only(OTHER_NODE.parse().unwrap());
        let gpu = || Place::Prefer("gpu".parse().unwrap());
        for (task, secs) in [
            (Waits::new("own-young").at(own), 10),
            (Waits::new("main-old").at(Place::Main), 20),
            (Waits::new("any-old"), 50),
            (Waits::new("any-young"), 30),
            (Waits::new("prefers").at(gpu()), 40),
            (Waits::new("not-ours").at(other), 60),
            (Waits::bulk("bulk"), 90),
            (Waits::bulk("main-bulk").at(Place::Main), 80),
        ] {
            task.put_ago(scratch, SECOND * secs).await;
        }
        let mut main = Main::new(scratch, 1);
        main.runs.prefer("gpu", true);
        for id in [
            "main-old", "own-young", "main-bulk", "any-old", "prefers", "any-young", "bulk",
        ] {
            let began = Instant::now();
            assert_eq!(main.wake_up().await, [id], "{}", scratch.name());
            // The only slot is held.
            assert!(main.wake_up().await.is_empty());
            let taken = main.runs.end().pop().unwrap();
            assert_eq!(taken.claim.attempts, 0);
            assert!(taken.sent >= began, "{id}");
            let task = scratch.store().get_task(id).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Processing);
            let (holder, held) = scratch.lease(id).await;
            assert!(held && holder.unwrap().contains(NODE), "{id}");
        }
        assert!(main.wake_up().await.is_empty());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_slot_that_is_bulks_turn_goes_to_bulk_of_anyone_before_own_interactive_work() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        for (task, secs) in [
            (Waits::new("main").at(Place::Main), 40),
            (Waits::new("any"), 30),
            (Waits::bulk("bulk"), 20),
            (Waits::bulk("main-bulk").at(Place::Main), 10),
        ] {
            task.put_ago(scratch, SECOND * secs).await;
        }
        let mut main = Main::new(scratch, 2);
        assert_eq!(
            main.wake_up().await,
            ["main-bulk", "main"],
            "{}",
            scratch.name()
        );
        main.assert_all_free();
        let taken = main.wake_up().await;
        assert_eq!(taken, ["bulk", "any"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn without_a_free_slot_nothing_is_looked_at_or_taken() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        // Taken at submit.
        let held = main.slots.taken_for(Interactive);
        Waits::new("t").put(main.store.as_ref()).await;
        assert!(main.wake_up().await.is_empty());
        main.runs.takes(false);
        drop(held);
        assert!(main.wake_up().await.is_empty());
        assert_eq!(main.gate.lines(), ["store_task"], "{}", scratch.name());

        main.runs.takes(true);
        assert_eq!(main.wake_up().await, ["t"]);
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn bulk_gets_the_next_of_two_slots_when_none_runs_and_a_single_slot_goes_to_interactive_first()
 {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for n in 0..3 {
            Waits::new(&format!("i{n}")).put(store.as_ref()).await;
            Waits::bulk(&format!("b{n}")).put(store.as_ref()).await;
        }
        let mut one = Main::new(scratch, 1);
        assert_eq!(one.wake_up().await, ["i0"], "{}", scratch.name());
        one.assert_all_free();

        let mut two = Main::new(scratch, 2);
        assert_eq!(two.wake_up().await, ["b0", "i1"], "{}", scratch.name());
        two.runs.end();
        assert_eq!(two.wake_up().await, ["b1", "i2"], "{}", scratch.name());
        two.runs.end();
        // One bulk run at most, whatever is free.
        assert_eq!(two.wake_up().await, ["b2"], "{}", scratch.name());
        two.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn bulk_work_is_left_when_a_submit_took_its_last_slot_during_the_look() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 3);
        for task in [Waits::bulk("b1"), Waits::bulk("b2"), Waits::new("i")] {
            task.put(main.store.as_ref()).await;
        }
        main.gate.hold_call("waiting");
        let slots = main.slots.clone();
        let submit = async {
            assert!(until(LONG, || main.gate.lines().contains(&"waiting".into())).await);
            let slot = slots.taken_for(Bulk);
            main.gate.release_call();
            slot
        };
        let ((), submitted) = tokio::join!(main.line.wake_up(), submit);
        assert_eq!(main.runs.running(), ["i"], "{}", scratch.name());
        // The second bulk task isn't even asked about.
        assert_eq!(main.runs.take_asked(), ["b1", "i"]);
        assert_eq!(main.calls("take"), 1);
        drop(submitted);
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn full_work_of_one_kind_never_hides_the_other() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::new(&scratch, 2);
    main.runs.cant("full", Can::NotNow);
    for n in 0..3000 {
        let task = Waits::new(&format!("full-{n:04}")).of("full");
        task.put(main.store.as_ref()).await;
    }
    Waits::new("z-behind").put(main.store.as_ref()).await;
    Waits::bulk("bulk").put(main.store.as_ref()).await;
    assert_eq!(main.wake_up().await, ["bulk", "z-behind"]);
    main.assert_all_free();
}

#[tokio::test]
async fn a_task_that_someone_else_took_since_the_look_is_skipped_without_a_new_look() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        for id in ["first", "second"] {
            Waits::new(id).put(main.store.as_ref()).await;
        }
        main.gate.hold_call("take");
        let other = scratch.store();
        let steal = async {
            assert!(until(LONG, || main.gate.lines().contains(&"take".into())).await);
            taken_elsewhere(other.as_ref(), "first").await;
            main.gate.release_call();
        };
        tokio::join!(main.line.wake_up(), steal);
        assert_eq!(main.runs.running(), ["second"], "{}", scratch.name());
        assert_eq!((main.calls("waiting"), main.calls("take")), (1, 2));
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_slot_reserved_for_a_look_that_found_nothing_is_free_again() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 2);
        assert!(main.wake_up().await.is_empty());
        main.assert_all_free();

        // The look fails.
        let (logs, _guard) = Logs::capture(Level::WARN);
        Waits::new("t").put(main.store.as_ref()).await;
        main.gate.fail_call("waiting", 0, 2);
        for _ in 0..2 {
            assert!(main.wake_up().await.is_empty());
            main.assert_all_free();
        }
        assert_eq!(logs.lines("could not look at the waiting tasks").len(), 1);

        // It is dropped.
        main.gate.shut();
        let dropped = timeout(Duration::from_millis(50), main.line.wake_up()).await;
        assert!(dropped.is_err());
        main.assert_all_free();
        main.gate.open();

        assert_eq!(main.wake_up().await, ["t"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_take_that_failed_is_logged_once_and_tried_again() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        let (logs, _guard) = Logs::capture(Level::WARN);
        Waits::new("t").put(main.store.as_ref()).await;
        main.gate.fail_call("take", 0, 2);
        for _ in 0..2 {
            assert!(main.wake_up().await.is_empty());
            main.assert_all_free();
        }
        assert_eq!(logs.lines("could not take a waiting task").len(), 1);
        assert_eq!(main.wake_up().await, ["t"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_take_without_an_answer_that_landed_is_given_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let ttl = Duration::from_millis(500);
        let mut main = Main::named(NODE, scratch, 1, ttl);
        Waits::new("t").put(main.store.as_ref()).await;
        main.gate.shut_after("take", true);
        assert!(main.wake_up().await.is_empty());
        main.gate.open();
        assert!(main.gate.lines().contains(&"free".into()));
        // The free waited behind the gate as well; the next one gets through.
        assert!(main.wake_up().await.is_empty());
        let waiting = row(scratch.store().as_ref(), "t").await;
        assert_eq!(waiting.attempts, 0, "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_take_that_may_still_land_is_given_back_until_its_claim_would_have_ended() {
    let scratch = Scratch::sqlite().await;
    let ttl = Duration::from_millis(500);
    let mut main = Main::named(NODE, &scratch, 1, ttl);
    Waits::new("t").put(main.store.as_ref()).await;
    main.gate.fail_call("take", 0, 1);
    for tries in 1..=2 {
        main.wake_up().await;
        assert_eq!(main.calls("free"), tries);
    }
    tokio::time::sleep(ttl).await;
    for _ in 0..2 {
        main.wake_up().await;
        assert_eq!(main.calls("free"), 3);
    }
    main.assert_all_free();
}

#[tokio::test]
async fn every_take_that_may_still_land_is_awaited_anew_while_the_database_is_silent() {
    let scratch = Scratch::sqlite().await;
    let ttl = Duration::from_millis(500);
    let mut main = Main::named(NODE, &scratch, 2, ttl);
    for id in ["a", "b"] {
        Waits::new(id).put(main.store.as_ref()).await;
    }
    main.gate.fail_call("take", 0, 2);
    main.gate.fail_call("free", 0, usize::MAX);
    while main.calls("take") < 2 {
        main.wake_up().await;
    }
    main.runs.takes(false);
    tokio::time::sleep(ttl).await;
    main.wake_up().await;

    // The database answers again: both takes may have been on their way.
    main.gate.fail_call("free", 0, 0);
    for _ in 0..2 {
        let before = main.calls("free");
        main.wake_up().await;
        assert_eq!(main.calls("free"), before + 2);
    }
    main.assert_all_free();
}

/// Whether the task `id` is held.
async fn held(scratch: &Scratch, id: &str) -> bool {
    let task = scratch.store().get_task(id).await.unwrap().unwrap();
    task.state == TaskState::Processing
}

#[tokio::test]
async fn a_take_that_lands_after_it_was_given_up_is_given_back_without_a_crash() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The first try to give it back is answered, or gives no answer either.
        for (id, silent) in [("answered", false), ("silent", true)] {
            let case = format!("{id}, {}", scratch.name());
            let mut main = Main::named(NODE, scratch, 1, Duration::from_millis(800));
            let store = scratch.store();
            Waits::new(id).put(store.as_ref()).await;
            main.gate.land_late();
            main.gate.hold_call("take");
            if silent {
                main.gate.hold_also("free");
            }
            assert!(main.wake_up().await.is_empty(), "{case}");
            assert_eq!(main.calls("free"), 1, "{case}");
            // It doesn't take the task again, which would end the late take.
            main.runs.takes(false);
            if silent {
                main.gate.release_only("free");
                assert!(main.wake_up().await.is_empty(), "{case}");
                assert_eq!(main.calls("free"), 2, "{case}");
            }
            assert!(!held(scratch, id).await, "{case}");

            main.gate.release_call();
            while !held(scratch, id).await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            main.wake_up().await;
            let waiting = row(store.as_ref(), id).await;
            assert_eq!(waiting.attempts, 0, "{case}");
            main.assert_all_free();
            taken_elsewhere(store.as_ref(), id).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_take_that_lands_while_the_line_stops_is_given_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let main = Main::named(NODE, scratch, 1, SECOND * 2);
        let store = scratch.store();
        Waits::new("t").put(store.as_ref()).await;
        main.gate.land_late();
        main.gate.hold_call("take");
        let line = tokio::spawn(main.line.run());
        let calls = |name: &str| main.gate.lines().iter().filter(|l| *l == name).count();
        assert!(until(LONG, || calls("take") == 1).await);
        main.runs.stop();
        // One answer already said that the task isn't held.
        assert!(until(LONG, || calls("free") == 2).await);
        main.gate.release_call();
        timeout(LONG, line).await.unwrap().unwrap();
        let waiting = row(store.as_ref(), "t").await;
        assert_eq!(waiting.attempts, 0, "{}", scratch.name());
        assert!(main.slots.reserve().is_some());
    })
    .await;
}

#[tokio::test]
async fn a_take_that_lands_after_a_drain_began_is_given_back_without_a_crash() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        Waits::new("t").put(main.store.as_ref()).await;
        main.gate.hold_call("take");
        let runs = Arc::clone(&main.runs);
        let drain = async {
            assert!(until(LONG, || main.gate.lines().contains(&"take".into())).await);
            runs.stop();
            main.gate.release_call();
        };
        tokio::join!(main.line.wake_up(), drain);
        assert!(main.runs.running().is_empty());
        let waiting = row(scratch.store().as_ref(), "t").await;
        assert_eq!(waiting.attempts, 0, "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn the_line_wakes_for_a_freed_slot_a_task_put_into_it_and_every_second() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let Main {
            line,
            runs,
            slots,
            store,
            gate,
        } = Main::new(scratch, 1);
        let waker = line.waker();
        let started = Instant::now();
        let line = tokio::spawn(line.run());
        // It ticks at once and then every second. This is soon after a tick, its
        // wake-up over.
        let after_a_tick = async || {
            let since = started.elapsed().subsec_millis();
            let rest = Duration::from_millis(u64::from(1200 - since));
            tokio::time::sleep(rest).await;
        };
        let runs_it = async |id: &str| {
            let began = Instant::now();
            let ran = until(LONG, || runs.running() == [id]).await;
            assert!(ran, "{id} was never taken, {}", scratch.name());
            began.elapsed()
        };

        after_a_tick().await;
        Waits::new("put").put(store.as_ref()).await;
        waker.task_waits();
        let took = runs_it("put").await;
        assert!(took < Duration::from_millis(600), "{took:?}");

        Waits::new("freed").put(store.as_ref()).await;
        after_a_tick().await;
        runs.end();
        let took = runs_it("freed").await;
        assert!(took < Duration::from_millis(600), "{took:?}");

        runs.end();
        tokio::time::sleep(Duration::from_millis(100)).await;
        Waits::new("ticked").put(store.as_ref()).await;
        runs_it("ticked").await;
        runs.end();

        // No busy loop.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let looks = gate.take_looks().len();
        assert!(looks < 20, "{looks} looks");
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let looks = gate.take_looks().len();
        assert!((1..=3).contains(&looks), "{looks} looks in 2 seconds");

        runs.stop();
        timeout(LONG, line).await.unwrap().unwrap();
        assert_eq!(slots.snapshot().both(), (1, 0));
        assert!(slots.reserve().is_some());
    })
    .await;
}

#[tokio::test]
async fn a_look_that_hangs_ends_with_the_stop() {
    let scratch = Scratch::sqlite().await;
    let main = Main::new(&scratch, 1);
    main.gate.hold_call("waiting");
    let line = tokio::spawn(main.line.run());
    assert!(until(LONG, || main.gate.lines().contains(&"waiting".into())).await);
    main.runs.stop();
    timeout(SECOND * 5, line).await.unwrap().unwrap();
    assert!(main.slots.reserve().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_lines_on_one_database_take_each_task_once() {
    let Some(scratch) = Scratch::surreal().await else {
        return;
    };
    let work = async {
        for round in 0..20 {
            let mains = [NODE, OTHER_NODE].map(|name| Main::named(name, &scratch, 4, LONG));
            let mut ids = Vec::new();
            for n in 0..12 {
                let id = format!("r{round}-{n:02}");
                let task = if n % 3 == 0 {
                    Waits::bulk(&id)
                } else {
                    Waits::new(&id)
                };
                task.put(mains[0].store.as_ref()).await;
                ids.push(id);
            }
            let [mut a, mut b] = mains;
            let mut taken = Vec::new();
            for _ in 0..20 {
                tokio::join!(a.line.wake_up(), b.line.wake_up());
                let ended = [a.runs.end(), b.runs.end()];
                taken.extend(ended.into_iter().flatten().map(|taken| taken.task.id));
                if taken.len() >= ids.len() {
                    break;
                }
            }
            taken.sort();
            assert_eq!(taken, ids, "round {round}");
            a.assert_all_free();
            b.assert_all_free();
        }
    };
    scratch.remove_after(work).await;
}
