//! A task with a counted crash runs alone.

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass::{Bulk, Interactive};

use super::fixture::{Can, Main, SECOND, Waits, crash, row, taken_elsewhere};
use crate::testing::store::Scratch;

#[tokio::test]
async fn a_crashed_task_runs_alone_and_the_line_waits_until_this_main_is_empty() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        for class in [Interactive, Bulk] {
            let id = |id: &str| format!("{class:?}-{id}");
            let (crashed, before, after) = (id("crashed"), id("before"), id("after"));
            let mut main = Main::new(scratch, 4);
            let store = scratch.store();
            // The class of the crashed task is the one to get the next slot.
            let task = match class {
                Interactive => Waits::bulk(&before),
                Bulk => Waits::new(&before),
            };
            task.put_ago(scratch, SECOND * 90).await;
            assert_eq!(main.wake_up().await, [before.as_str()]);

            let task = match class {
                Interactive => Waits::new(&crashed),
                Bulk => Waits::bulk(&crashed),
            };
            task.put_ago(scratch, SECOND * 60).await;
            crash(store.as_ref(), &crashed).await;
            for (younger, secs) in [
                (Waits::new(&after), 30),
                (Waits::bulk(&id("after-bulk")), 20),
            ] {
                younger.put_ago(scratch, SECOND * secs).await;
            }

            // Something runs: nothing at all is taken beside it, by anyone.
            let case = format!("{class:?}, {}", scratch.name());
            for _ in 0..2 {
                assert!(main.wake_up().await.is_empty(), "{case}");
                assert!(main.slots.reserve().is_none(), "{case}");
            }
            // Neither work that would be next by now nor a submit gets in
            // front of it.
            let own = Waits::new(&id("own")).at(Place::Main);
            own.put(store.as_ref()).await;
            let submit = main.slots.join(Interactive);
            main.runs.end();
            assert_eq!(main.wake_up().await, [crashed.as_str()], "{case}");
            assert_eq!(main.slots.snapshot().both(), (4, 1, 1), "{case}");

            // It runs: nothing beside it.
            assert!(main.wake_up().await.is_empty(), "{case}");
            drop(submit);
            let taken = main.runs.end().pop().unwrap();
            assert_eq!(taken.claim.attempts, 1);
            drop(taken);
            let mut rest = main.wake_up().await;
            rest.sort();
            assert_eq!(rest, [after, id("after-bulk"), id("own")], "{case}");
            main.assert_all_free();
        }
    })
    .await;
}

#[tokio::test]
async fn a_crashed_task_waits_for_the_slots_taken_at_submit() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 4);
        let submitted = main.slots.acquire(Interactive).await;
        Waits::new("crashed").put(main.store.as_ref()).await;
        crash(main.store.as_ref(), "crashed").await;
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        drop(submitted);
        assert_eq!(main.wake_up().await, ["crashed"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_crashed_task_keeps_no_slot_closed_while_this_main_takes_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 4);
        let submitted = main.slots.acquire(Interactive).await;
        Waits::new("crashed").put(main.store.as_ref()).await;
        crash(main.store.as_ref(), "crashed").await;
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        assert!(main.slots.reserve().is_none());

        // Too much memory, say.
        main.runs.takes(false);
        assert!(main.wake_up().await.is_empty());
        drop(main.slots.reserve().expect("the slots are open"));

        main.runs.takes(true);
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        drop(submitted);
        assert_eq!(main.wake_up().await, ["crashed"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_crashed_task_this_main_cant_run_is_passed_over_without_waiting() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        for can in [Can::NotUntilChange, Can::NotNow] {
            let id = |id: &str| format!("{can:?}-{id}");
            let (crashed, before, after) = (id("crashed"), id("before"), id("after"));
            let mut main = Main::new(scratch, 4);
            main.runs.cant("missing", can);
            Waits::new(&before).put(main.store.as_ref()).await;
            assert_eq!(main.wake_up().await, [before]);
            let task = Waits::new(&crashed).of("missing");
            task.put(main.store.as_ref()).await;
            crash(main.store.as_ref(), &crashed).await;
            Waits::new(&after).put(main.store.as_ref()).await;
            assert_eq!(main.wake_up().await, [after], "{}", scratch.name());
            main.assert_all_free();
        }
    })
    .await;
}

#[tokio::test]
async fn a_crashed_task_that_someone_else_took_meanwhile_doesnt_hold_the_line_up() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 4);
        let store = scratch.store();
        Waits::new("before").put(store.as_ref()).await;
        assert_eq!(main.wake_up().await, ["before"]);
        Waits::new("crashed").put(store.as_ref()).await;
        crash(store.as_ref(), "crashed").await;
        Waits::new("after").put(store.as_ref()).await;
        assert!(main.wake_up().await.is_empty());

        assert_eq!(row(store.as_ref(), "crashed").await.attempts, 1);
        taken_elsewhere(store.as_ref(), "crashed").await;
        // `before` still runs.
        assert_eq!(main.wake_up().await, ["after"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_crashed_task_this_main_can_no_longer_run_stops_waiting() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        for (can, stops) in [(Can::NotUntilChange, true), (Can::NotNow, false)] {
            let id = |id: &str| format!("{can:?}-{id}");
            let (crashed, before, after) = (id("crashed"), id("before"), id("after"));
            let mut main = Main::new(scratch, 4);
            let store = scratch.store();
            Waits::new(&before).put(store.as_ref()).await;
            assert_eq!(main.wake_up().await, [before]);
            let task = Waits::new(&crashed).of("removed");
            task.put(store.as_ref()).await;
            crash(store.as_ref(), &crashed).await;
            Waits::new(&after).put(store.as_ref()).await;
            assert!(main.wake_up().await.is_empty());

            // A reload took its model, or gave it a lower limit. `before` still
            // runs.
            main.runs.cant("removed", can);
            let case = format!("{can:?}, {}", scratch.name());
            let took = main.wake_up().await;
            assert_eq!(took == [after.clone()], stops, "{case}: {took:?}");
            assert_eq!(main.slots.reserve().is_some(), stops, "{case}");
            main.assert_ends(&[&crashed, &after]).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_crashed_task_keeps_its_turn_when_the_database_fails_as_the_main_is_empty() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // The first look, the page of its line that it is on, and its take.
        for (i, (call, pass)) in [("waiting", 0), ("waiting", 1), ("take", 0)]
            .into_iter()
            .enumerate()
        {
            let case = format!("{call} after {pass}, {}", scratch.name());
            let id = |id: &str| format!("{i}-{id}");
            let (crashed, own) = (id("crashed"), id("own"));
            let mut main = Main::new(scratch, 4);
            main.runs.cant("missing", Can::NotUntilChange);
            let store = scratch.store();
            let submitted = main.slots.acquire(Interactive).await;
            let mut ids = vec![crashed.clone()];
            // More than a first page holds.
            for n in 0..10 {
                let older = id(&format!("older-{n}"));
                let task = Waits::new(&older).of("missing");
                task.put_ago(scratch, SECOND * 60).await;
                ids.push(older);
            }
            Waits::new(&crashed).put(store.as_ref()).await;
            crash(store.as_ref(), &crashed).await;
            assert!(main.wake_up().await.is_empty(), "{case}");
            let other = Waits::new(&own).at(Place::Main);
            other.put(store.as_ref()).await;

            main.line.bound_drops().drop_all();
            main.gate.fail_call(call, pass, 1);
            drop(submitted);
            assert!(main.wake_up().await.is_empty(), "{case}");
            assert!(main.slots.reserve().is_none(), "{case}");
            assert_eq!(main.wake_up().await, [crashed.as_str()], "{case}");
            main.runs.end();
            assert_eq!(main.wake_up().await, [own.as_str()], "{case}");
            ids.push(own);
            let ids: Vec<_> = ids.iter().map(String::as_str).collect();
            main.assert_ends(&ids).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_failure_behind_a_crashed_task_that_had_its_turn_keeps_no_slot_closed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // It was passed over, or somebody else took it; what is behind it, more
        // than a first page, is in another line or its own.
        for (i, (passed_over, behind)) in [
            (true, Place::Main),
            (true, Place::Any),
            (false, Place::Main),
        ]
        .into_iter()
        .enumerate()
        {
            let case = format!("{passed_over}, {behind}, {}", scratch.name());
            let id = |id: &str| format!("{i}-{id}");
            let crashed = id("crashed");
            let mut main = Main::new(scratch, 4);
            main.runs.cant("missing", Can::NotUntilChange);
            let store = scratch.store();
            let submitted = main.slots.acquire(Interactive).await;
            let task = Waits::new(&crashed).of("removed");
            task.put_ago(scratch, SECOND * 60).await;
            crash(store.as_ref(), &crashed).await;
            assert!(main.wake_up().await.is_empty(), "{case}");
            if passed_over {
                main.runs.cant("removed", Can::NotUntilChange);
            } else {
                taken_elsewhere(store.as_ref(), &crashed).await;
            }
            let mut ids = vec![crashed];
            for n in 0..10 {
                let younger = id(&format!("younger-{n}"));
                let task = Waits::new(&younger).at(behind.clone()).of("missing");
                task.put(store.as_ref()).await;
                ids.push(younger);
            }
            drop(submitted);
            let looks = main.calls("waiting");
            main.gate.fail_call("waiting", 1, 1);
            assert!(main.wake_up().await.is_empty(), "{case}");
            assert_eq!(main.calls("waiting") - looks, 2, "{case}");
            drop(main.slots.reserve().expect("the slots are open"));
            let ids: Vec<_> = ids.iter().map(String::as_str).collect();
            main.assert_ends(&ids).await;
        }
    })
    .await;
}
