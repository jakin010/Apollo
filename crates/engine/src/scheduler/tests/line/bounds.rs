//! Where each look starts.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass::{self, Bulk, Interactive};
use apollo_storage::dto::{FreeEnd, Freed};
use apollo_storage::store::Storage;

use super::fixture::{Can, Main, SECOND, Waits, from_the_start, taken_elsewhere};
use crate::scheduler::tests::fixture::{LONG, OTHER_NODE, until};
use crate::testing::store::Scratch;

/// Moves tokio's clock on. The database's own stays.
async fn later(by: Duration) {
    tokio::time::pause();
    tokio::time::advance(by).await;
    tokio::time::resume();
}

/// The lines the looks of a main with one slot start at.
fn all_lines() -> Vec<(Place, WorkClass)> {
    let own = Place::Only("node-a".parse().unwrap());
    let mut lines = Vec::new();
    for rank in [vec![Place::Main, own], vec![Place::Any]] {
        for class in [Interactive, Bulk] {
            lines.extend(rank.iter().map(|place| (place.clone(), class)));
        }
    }
    lines
}

#[tokio::test]
async fn a_line_passed_over_for_lasting_reasons_is_walked_from_the_start_once_in_ten_seconds() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        main.runs.cant("missing", Can::NotUntilChange);
        let ids: Vec<_> = (0..20).map(|n| format!("t{n:02}")).collect();
        for id in &ids {
            let task = Waits::new(id).of("missing");
            task.put_unnamed(scratch, LONG).await;
        }
        assert!(main.wake_up().await.is_empty());
        assert_eq!(main.runs.take_asked(), ids, "{}", scratch.name());
        // Its wait is spread the first time: it is due after 5 seconds, 15 and
        // 25.
        from_the_start(&main);
        let mut walked = 0;
        for _ in 0..30 {
            later(SECOND).await;
            assert!(main.wake_up().await.is_empty());
            let starts = from_the_start(&main);
            let anyones = (Place::Any, Interactive);
            if starts.contains(&anyones) {
                walked += 1;
                assert_eq!(main.runs.take_asked(), ids, "{}", scratch.name());
            } else {
                assert!(main.runs.take_asked().is_empty(), "{}", scratch.name());
            }
        }
        assert_eq!(walked, 3, "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_line_passed_over_for_a_passing_reason_is_walked_at_every_wake_up() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        main.runs.cant("full", Can::NotNow);
        for id in ["t1", "t2"] {
            Waits::new(id).of("full").put_unnamed(scratch, LONG).await;
        }
        for _ in 0..3 {
            assert!(main.wake_up().await.is_empty());
            assert_eq!(main.runs.take_asked(), ["t1", "t2"], "{}", scratch.name());
        }
        main.runs.can("full");
        assert_eq!(main.wake_up().await, ["t1"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn an_empty_line_gets_a_bound() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        assert!(main.wake_up().await.is_empty());
        assert_eq!(from_the_start(&main), all_lines(), "{}", scratch.name());
        assert!(main.wake_up().await.is_empty());
        assert_eq!(from_the_start(&main), [], "{}", scratch.name());
        // What comes in stands behind the bound.
        Waits::new("new").put(main.store.as_ref()).await;
        assert_eq!(main.wake_up().await, ["new"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn lines_that_started_at_the_start_together_dont_all_do_so_again_in_one_wake_up() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::new(&scratch, 1);
    main.wake_up().await;
    assert_eq!(from_the_start(&main).len(), 6);
    // The six are due 10/6 seconds apart.
    let mut again = Vec::new();
    for _ in 0..6 {
        later(Duration::from_millis(1700)).await;
        main.wake_up().await;
        again.push(from_the_start(&main).len());
    }
    assert_eq!(again[0], 1, "{again:?}");
    assert!(again.iter().all(|&lines| lines <= 3), "{again:?}");
}

#[tokio::test]
async fn lines_that_are_each_alone_in_their_look_dont_keep_starting_at_the_start_together() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::new(&scratch, 3);
    // The first look takes the bulk task and judges neither of the others. The
    // second one takes that of `main`, so the third is alone at the last line.
    let own = Waits::new("own").at(Place::Main);
    for task in [Waits::bulk("bulk"), own, Waits::new("any")] {
        task.put(main.store.as_ref()).await;
    }
    assert_eq!(main.wake_up().await, ["bulk", "own", "any"]);
    main.runs.end();
    assert_eq!(from_the_start(&main).len(), 6 + 2 + 1);
    let mut together = 0;
    for _ in 0..12 {
        later(SECOND).await;
        main.wake_up().await;
        together = together.max(from_the_start(&main).len());
    }
    assert!((1..=2).contains(&together), "{together} lines at once");
}

#[tokio::test]
async fn a_task_that_enters_in_front_of_the_bound_is_found_at_the_next_look() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        let store = scratch.store();
        Waits::new("freed").put_ago(scratch, LONG).await;
        taken_elsewhere(store.as_ref(), "freed").await;
        assert!(main.wake_up().await.is_empty());

        // A claim that another main frees, through its own store.
        let other: Arc<dyn Storage> = scratch.store();
        let freed = Freed::given_back(Place::Any);
        let end = other.free("freed", "freed", &freed).await.unwrap();
        assert_eq!(end, FreeEnd::Freed);
        Waits::new("younger").put(store.as_ref()).await;
        assert_eq!(main.wake_up().await, ["freed"], "{}", scratch.name());
        main.runs.end();
        assert_eq!(main.wake_up().await, ["younger"]);
        main.runs.end();

        // One that was stored late, and one that moved to another place.
        Waits::new("late").put_ago(scratch, LONG).await;
        assert_eq!(main.wake_up().await, ["late"], "{}", scratch.name());
        main.runs.end();
        Waits::new("moved").put_ago(scratch, LONG).await;
        taken_elsewhere(store.as_ref(), "moved").await;
        let freed = Freed::handed_over(Place::Main);
        let end = store.free("moved", "moved", &freed).await.unwrap();
        assert_eq!(end, FreeEnd::Freed);
        assert_eq!(main.wake_up().await, ["moved"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_task_is_found_once_its_head_start_ends_or_its_place_opens() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        main.runs.prefer("gpu", false);
        let gpu = || Place::Prefer("gpu".parse().unwrap());
        let task = Waits::new("ends").at(gpu()).head_start(SECOND);
        task.put_ago(scratch, LONG).await;
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        assert!(main.runs.take_asked().is_empty());
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(main.wake_up().await, ["ends"], "{}", scratch.name());
        main.runs.end();

        let task = Waits::new("opens").at(gpu()).head_start(LONG);
        task.put_ago(scratch, LONG).await;
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        main.runs.prefer("gpu", true);
        assert_eq!(main.wake_up().await, ["opens"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn dropped_bounds_let_every_line_start_at_the_start() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        main.runs.cant("missing", Can::NotUntilChange);
        Waits::new("t").of("missing").put(main.store.as_ref()).await;
        assert!(main.wake_up().await.is_empty());
        from_the_start(&main);
        main.runs.can("missing");
        main.line.bound_drops().drop_all();
        assert_eq!(main.wake_up().await, ["t"], "{}", scratch.name());
        assert_eq!(from_the_start(&main), all_lines());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_look_that_began_before_a_model_appeared_doesnt_bring_the_old_bound_back() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        main.runs.cant("missing", Can::NotUntilChange);
        // The first page is full, so the walk asks for a second one.
        for n in 0..8 {
            let task = Waits::new(&format!("t{n}")).of("missing");
            task.put_unnamed(scratch, LONG).await;
        }
        let drops = main.line.bound_drops();
        // The first page answers, and the next call waits.
        main.gate.shut_after("waiting", false);
        let appears = async {
            let paged = || main.gate.lines().iter().filter(|l| *l == "waiting").count() == 2;
            assert!(until(LONG, paged).await);
            main.runs.can("missing");
            drops.drop_all();
            main.gate.open();
        };
        tokio::join!(main.line.wake_up(), appears);
        assert!(main.runs.running().is_empty());
        from_the_start(&main);
        assert_eq!(main.wake_up().await, ["t0"], "{}", scratch.name());
        assert_eq!(from_the_start(&main), all_lines());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_take_that_failed_doesnt_move_the_bound() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        // The only task, so the walk comes to the end of its line.
        Waits::new("t").put_unnamed(scratch, LONG).await;
        main.gate.fail_call("take", 0, 1);
        assert!(main.wake_up().await.is_empty());
        main.gate.take_looks();
        assert_eq!(main.wake_up().await, ["t"], "{}", scratch.name());
        assert_eq!(from_the_start(&main), [], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_bound_moved_back_by_what_entered_stays_there_when_the_walk_is_cut_off_before_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        assert!(main.wake_up().await.is_empty());
        Waits::new("entered").put_ago(scratch, LONG).await;
        // The first look names it, and the second one, at its line, fails.
        main.gate.take_looks();
        main.gate.fail_call("waiting", 1, 1);
        assert!(main.wake_up().await.is_empty());
        let again = main.gate.take_looks().pop().unwrap();
        assert_eq!(again.lines.len(), 1);

        assert!(main.gate.take_looks().is_empty());
        assert_eq!(main.wake_up().await, ["entered"], "{}", scratch.name());
        let looks = main.gate.take_looks();
        // It started there at once: no second look at the line.
        assert_eq!(looks.len(), 1);
        assert!(
            looks[0].lines.contains(&again.lines[0]),
            "{}",
            scratch.name()
        );
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_still_older_task_that_enters_during_the_second_look_is_where_the_next_one_starts() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        assert!(main.wake_up().await.is_empty());
        Waits::new("old").put_ago(scratch, SECOND * 30).await;
        // The first look answers, and the second one waits.
        let looked = main.calls("waiting");
        main.gate.shut_after("waiting", false);
        let enters = async {
            let lines = || main.gate.lines();
            let looks = || lines().iter().filter(|l| *l == "waiting").count();
            assert!(until(LONG, || looks() == looked + 2).await);
            Waits::new("older").put_ago(scratch, LONG).await;
            main.gate.open();
        };
        tokio::join!(main.line.wake_up(), enters);
        assert_eq!(main.runs.running(), ["old"], "{}", scratch.name());
        main.runs.end();
        main.gate.take_looks();
        assert_eq!(main.wake_up().await, ["older"], "{}", scratch.name());
        assert_eq!(main.gate.take_looks().len(), 1, "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_task_older_than_the_one_taken_from_another_place_is_not_skipped() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, 1);
        main.runs.prefer(OTHER_NODE, true);
        main.runs.cant("missing", Can::NotUntilChange);
        let prefers = || Place::Prefer(OTHER_NODE.parse().unwrap());
        // The walk judges `a1`, takes `p`, and never comes to `a2`.
        for (task, secs) in [
            (Waits::new("a1").of("missing"), 50),
            (Waits::new("p").at(prefers()), 40),
            (Waits::new("a2"), 30),
        ] {
            task.put_unnamed(scratch, SECOND * secs).await;
        }
        assert_eq!(main.wake_up().await, ["p"], "{}", scratch.name());
        assert_eq!(main.runs.take_asked(), ["a1", "p"]);
        main.runs.end();
        assert_eq!(main.wake_up().await, ["a2"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}
