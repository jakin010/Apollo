//! What a pass of the clean-up frees and ends, and what it leaves.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::{ErrorKind, Input, TaskError, TaskState, Url};
use apollo_storage::dto::{FreeEnd, Freed, Held, Node, NodeKind, Renewed};
use apollo_storage::store::Storage;

use super::fixture::{
    HOUR, LEASE, MINUTE, Main, SECOND, Waits, crash_twice, ended, helper, hold, lapse, main_holder,
    progress, put_stages, state, states, upload,
};
use crate::testing::config::{CLASSIFY, JUDGED};
use crate::testing::recorder::Recorder;
use crate::testing::store::Scratch;
use crate::testing::{Logs, WAIT, wait_within};

const QUEUED: TaskState = TaskState::Queued;
const PROCESSING: TaskState = TaskState::Processing;
const FAILED: TaskState = TaskState::Failed;
const CANCELLED: TaskState = TaskState::Cancelled;

const JUST_OVER_GONE: Duration = Duration::from_secs(5 * 60 + 1);

fn failed(kind: ErrorKind, message: &str) -> (TaskState, Option<TaskError>) {
    (FAILED, Some(TaskError::new(kind, message)))
}

fn third_crash() -> (TaskState, Option<TaskError>) {
    let message = "task interrupted by 3 crashes; giving up";
    failed(ErrorKind::Internal, message)
}

fn local_file() -> Input {
    Input::Image(Url {
        main: "https://example.com/a".into(),
        fallback: Some("file:///pictures/a.png".into()),
    })
}

/// A row as the main `name` writes it, seen now.
async fn put_main(store: &dyn Storage, name: &str, process: &str, models_json: Option<&str>) {
    let node = Node {
        name: name.into(),
        kind: NodeKind::Main,
        process: process.into(),
        room: None,
        version: None,
        settings_hash: None,
        address: None,
        models_json: models_json.map(str::to_string),
    };
    assert!(store.put_node(&node).await.unwrap());
}

const KNOWS_NOTHING: Option<&str> = Some(r#"{"models":[],"judges":[]}"#);

#[tokio::test]
async fn a_waiting_task_whose_cancel_was_asked_ends_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, "main-a", JUDGED);
        let store = scratch.store();
        for id in ["plan", "late"] {
            Waits::new(id).put(store.as_ref()).await;
        }
        Waits::judge("judge", "profiles").put(store.as_ref()).await;
        Waits::new("held").put(store.as_ref()).await;
        hold(store.as_ref(), "held", &main_holder("main-b")).await;
        for id in ["plan", "late", "judge", "held"] {
            assert!(store.request_cancel(id).await.unwrap().is_stored());
        }
        // The cancel wins over an end time nobody has stored yet.
        scratch.pass_deadline("late", SECOND).await;

        main.clean().await;
        for id in ["plan", "late", "judge"] {
            let end = ended(store.as_ref(), id).await;
            assert_eq!(end, (CANCELLED, None), "{} {id}", scratch.name());
        }
        // Its holder ends it.
        assert_eq!(state(store.as_ref(), "held").await, PROCESSING);
        assert_eq!(main.counts(), (0, 1, 0), "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_waiting_task_fails_once_its_end_time_has_passed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", JUDGED);
        // Nobody holds it, so no contact is needed.
        main.contact.connected(false);
        let store = scratch.store();
        for id in ["plan", "in-time"] {
            Waits::new(id).put(store.as_ref()).await;
        }
        Waits::judge("judge", "profiles").put(store.as_ref()).await;
        for id in ["plan", "judge"] {
            scratch.pass_deadline(id, SECOND).await;
        }
        let plan = store.get_task("plan").await.unwrap().unwrap();
        let judge = store.get_task("judge").await.unwrap().unwrap();

        main.clean().await;
        let (state_of_plan, error) = ended(store.as_ref(), "plan").await;
        let error = error.unwrap();
        assert_eq!(error, plan.waited_out_error(), "{name}");
        assert_eq!(
            (state_of_plan, error.kind),
            (FAILED, ErrorKind::WaitExpired)
        );
        assert!(error.message.starts_with("waited "), "{}", error.message);
        let end = ended(store.as_ref(), "judge").await;
        assert_eq!(end, (FAILED, Some(judge.waited_out_error())), "{name}");
        assert_eq!(state(store.as_ref(), "in-time").await, QUEUED);
        assert_eq!(main.counts(), (1, 0, 1), "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_held_task_is_cut_off_30_s_after_its_end_time() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", JUDGED);
        let store = scratch.store();
        for id in ["over", "within", "cancelled", "own"] {
            Waits::new(id).put(store.as_ref()).await;
        }
        Waits::judge("judge", "profiles").put(store.as_ref()).await;
        for id in ["over", "within", "cancelled", "judge"] {
            hold(store.as_ref(), id, &helper()).await;
        }
        // A run of its own that doesn't stop either.
        hold(store.as_ref(), "own", &main_holder("main-a")).await;
        let _run = main.scheduler.hold_claim("own", "own", Instant::now());
        for id in ["over", "cancelled", "judge", "own"] {
            scratch.pass_deadline(id, 31 * SECOND).await;
        }
        scratch.pass_deadline("within", 20 * SECOND).await;
        assert!(store.request_cancel("cancelled").await.unwrap().is_stored());

        // The holder may have been cut off from the database as well.
        main.contact.connected_since(Instant::now() - 25 * SECOND);
        main.clean().await;
        let ids = ["over", "within", "cancelled", "judge", "own"];
        for (id, state) in states(store.as_ref(), &ids).await {
            assert_eq!(state, PROCESSING, "{name} {id}");
        }

        main.contact.connected_since(Instant::now() - 30 * SECOND);
        main.clean().await;
        let cut_off = failed(ErrorKind::WaitExpired, "cut off at its end time");
        for id in ["over", "own"] {
            assert_eq!(ended(store.as_ref(), id).await, cut_off, "{name} {id}");
        }
        let end = ended(store.as_ref(), "cancelled").await;
        assert_eq!(end, (CANCELLED, None), "{name}");
        let (_, error) = ended(store.as_ref(), "judge").await;
        assert_eq!(error.unwrap().kind, ErrorKind::Timeout, "{name}");
        assert_eq!(state(store.as_ref(), "within").await, PROCESSING, "{name}");
        assert_eq!(main.counts(), (1, 0, 1), "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_lapse_counts_only_after_a_whole_claim_of_contact() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let lapse_new = async |case: &str| {
            let holders = [("main", main_holder("main-b")), ("helper", helper())];
            let ids = holders.each_ref().map(|(of, _)| format!("{case}-{of}"));
            for (id, (_, holder)) in ids.iter().zip(&holders) {
                Waits::new(id).put(store.as_ref()).await;
                hold(store.as_ref(), id, holder).await;
                scratch.expire_lease(id, SECOND).await;
            }
            ids
        };
        // After an outage the contact begins anew.
        for round in ["first", "again"] {
            for (secs, of_main, of_helper) in [
                (29, PROCESSING, PROCESSING),
                (30, QUEUED, PROCESSING),
                (119, QUEUED, PROCESSING),
                (120, QUEUED, QUEUED),
            ] {
                let case = format!("{round}-{secs}");
                let ids = lapse_new(&case).await;
                let since = Instant::now() - secs * SECOND;
                main.contact.connected_since(since);
                main.clean().await;
                let found = [
                    state(store.as_ref(), &ids[0]).await,
                    state(store.as_ref(), &ids[1]).await,
                ];
                assert_eq!(found, [of_main, of_helper], "{name} {case}");
            }
            let ids = lapse_new(&format!("{round}-outage")).await;
            main.contact.connected(false);
            main.clean().await;
            for id in &ids {
                assert_eq!(state(store.as_ref(), id).await, PROCESSING, "{name} {id}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn the_claims_of_this_process_are_never_freed_by_its_own_pass() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        for id in ["runs", "given-back", "left"] {
            Waits::new(id).put(store.as_ref()).await;
            hold(store.as_ref(), id, &main_holder("main-a")).await;
            scratch.expire_lease(id, HOUR).await;
        }
        let run = main.scheduler.hold_claim("runs", "runs", Instant::now());
        let freed = Freed::given_back(Place::Any);
        let claims = main.scheduler.claims();
        claims.give_back_unanswered("given-back", "given-back".into(), freed);

        main.clean().await;
        let ids = ["given-back", "left", "runs"];
        let states: Vec<_> = states(store.as_ref(), &ids).await.into_values().collect();
        // One that nothing here holds any more is freed.
        assert_eq!(
            states,
            [PROCESSING, QUEUED, PROCESSING],
            "{}",
            scratch.name()
        );

        drop(run);
        main.clean().await;
        assert_eq!(state(store.as_ref(), "runs").await, QUEUED);
    })
    .await;
}

#[tokio::test]
async fn a_task_that_crashed_three_times_without_progress_fails_and_one_with_progress_goes_on() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", JUDGED);
        let store = scratch.store();
        for id in ["stuck", "goes-on", "cancelled"] {
            Waits::new(id).put(store.as_ref()).await;
        }
        Waits::judge("judge", "profiles").put(store.as_ref()).await;
        for id in ["stuck", "goes-on", "cancelled", "judge"] {
            crash_twice(store.as_ref(), id).await;
            lapse(scratch, id).await;
        }
        progress(store.as_ref(), "goes-on", "vit").await;
        assert!(store.request_cancel("cancelled").await.unwrap().is_stored());

        main.clean().await;
        for id in ["stuck", "judge"] {
            assert_eq!(
                ended(store.as_ref(), id).await,
                third_crash(),
                "{name} {id}"
            );
        }
        let end = ended(store.as_ref(), "cancelled").await;
        assert_eq!(end, (CANCELLED, None), "{name}");
        let task = store.get_task("goes-on").await.unwrap().unwrap();
        assert_eq!((task.state, task.attempts), (QUEUED, 0), "{name}");
        assert_eq!(main.counts(), (1, 0, 0), "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_holder_that_renews_right_before_the_finish_of_its_third_crash_keeps_its_task() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        // The second asks to be cancelled, so its finish takes two writes: the
        // holder renews between them.
        for (id, cancelled) in [("slow", false), ("asked", true)] {
            let case = format!("{} {id}", scratch.name());
            Waits::new(id).put(store.as_ref()).await;
            crash_twice(store.as_ref(), id).await;
            lapse(scratch, id).await;
            if cancelled {
                assert!(store.request_cancel(id).await.unwrap().is_stored());
                main.gate.shut_after("finish_task", true);
            } else {
                main.gate.hold_call("finish_task");
            }
            let before = main.calls("finish_task");
            let gate = &main.gate;
            let renew = async {
                let finishing = || {
                    let lines = gate.lines();
                    let finishes = lines.iter().filter(|line| *line == "finish_task");
                    finishes.count() > before && gate.is_shut() == cancelled
                };
                assert!(wait_within(WAIT, finishing).await, "{case}");
                let held = Held {
                    task_id: id.into(),
                    token: id.into(),
                };
                let renewed = store.renew(&[held], LEASE).await.unwrap();
                assert!(matches!(renewed[..], [Renewed::Held { .. }]), "{case}");
                gate.release_call();
                gate.open();
            };
            tokio::join!(main.clean_up.pass(), renew);
            assert_eq!(state(store.as_ref(), id).await, PROCESSING, "{case}");

            // Once it really is gone, the task ends.
            scratch.expire_lease(id, SECOND).await;
            main.clean().await;
            let end = if cancelled {
                (CANCELLED, None)
            } else {
                third_crash()
            };
            assert_eq!(ended(store.as_ref(), id).await, end, "{case}");
        }
    })
    .await;
}

#[tokio::test]
async fn work_tied_to_a_gone_main_fails_and_names_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let own = Waits::new("own").tied("main-a", upload());
        own.put(store.as_ref()).await;
        let sent = Waits::new("upload").tied("main-b", upload());
        sent.put(store.as_ref()).await;
        let file = Waits::new("file").tied("main-b", local_file());
        file.put(store.as_ref()).await;

        main.clean().await;
        let fetch = |message: &str| failed(ErrorKind::Fetch, message);
        assert_eq!(
            ended(store.as_ref(), "upload").await,
            fetch("the input was uploaded to `main-b`, which is gone; submit it again"),
            "{name}"
        );
        assert_eq!(
            ended(store.as_ref(), "file").await,
            fetch("the input names a local file on `main-b`, which is gone; submit it again"),
            "{name}"
        );
        assert_eq!(state(store.as_ref(), "own").await, QUEUED, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_stopped_main_that_comes_back_within_five_minutes_loses_no_upload() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::shared(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let sent = Waits::new("upload").tied("main-b", upload());
        sent.put(store.as_ref()).await;
        put_main(store.as_ref(), "main-b", "p1", KNOWS_NOTHING).await;
        assert!(store.stop_node("main-b", "p1").await.unwrap());
        scratch.set_last_seen("main-b", 290 * SECOND).await;
        main.clean().await;
        assert_eq!(state(store.as_ref(), "upload").await, QUEUED, "{name}");

        // It comes back, and later it crashes.
        put_main(store.as_ref(), "main-b", "p2", KNOWS_NOTHING).await;
        main.clean().await;
        assert_eq!(state(store.as_ref(), "upload").await, QUEUED, "{name}");
        scratch.set_last_seen("main-b", JUST_OVER_GONE).await;
        // This main may have missed its sign of life.
        main.contact.connected_since(Instant::now() - 299 * SECOND);
        main.clean().await;
        assert_eq!(state(store.as_ref(), "upload").await, QUEUED, "{name}");

        main.contact.connected_since(Instant::now() - 5 * MINUTE);
        main.clean().await;
        let (_, error) = ended(store.as_ref(), "upload").await;
        assert!(error.unwrap().message.contains("`main-b`, which is gone"));
    })
    .await;
}

#[tokio::test]
async fn a_main_that_comes_during_the_look_for_gone_ones_loses_no_upload() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::shared(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let old = Waits::new("of-gone").tied("main-c", upload());
        old.put(store.as_ref()).await;
        main.gate.shut_after("nodes", true);
        let gate = &main.gate;
        let come = async {
            assert!(wait_within(WAIT, || gate.is_shut()).await, "{name}");
            put_main(store.as_ref(), "main-b", "p1", KNOWS_NOTHING).await;
            let sent = Waits::new("fresh").tied("main-b", upload());
            sent.put(store.as_ref()).await;
            gate.open();
        };
        tokio::join!(main.clean_up.pass(), come);
        assert_eq!(state(store.as_ref(), "fresh").await, QUEUED, "{name}");
        let (_, error) = ended(store.as_ref(), "of-gone").await;
        assert!(error.unwrap().message.contains("`main-c`, which is gone"));
    })
    .await;
}

#[tokio::test]
async fn no_upload_fails_while_who_is_there_cant_be_read_again() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::shared(&scratch, "main-a", CLASSIFY);
    let store = scratch.store();
    let sent = Waits::new("upload").tied("main-b", upload());
    sent.put(store.as_ref()).await;
    main.gate.fail_call("nodes", 1, 1);
    main.clean().await;
    assert_eq!(state(store.as_ref(), "upload").await, QUEUED);
    main.contact.connected_since(Instant::now() - HOUR);
    main.clean().await;
    assert_eq!(state(store.as_ref(), "upload").await, FAILED);
}

#[tokio::test]
async fn cancelled_work_that_nobody_can_run_ends_cancelled() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["gone"]).await;
        // More than one pass reads of a kind.
        let mut ids = Vec::new();
        for n in 0..70 {
            let tied = format!("tied-{n}");
            let task = Waits::new(&tied).tied("main-b", upload());
            task.put(store.as_ref()).await;
            let unknown = format!("unknown-{n}");
            let task = Waits::new(&unknown).of(&revision);
            task.put(store.as_ref()).await;
            ids.extend([tied, unknown]);
        }
        for id in &ids {
            assert!(store.request_cancel(id).await.unwrap().is_stored());
        }
        main.clean().await;
        for id in &ids {
            let end = ended(store.as_ref(), id).await;
            assert_eq!(end, (CANCELLED, None), "{name} {id}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_cancel_right_before_the_finish_of_work_nobody_can_run_wins() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["gone"]).await;
        for id in ["tied", "unknown"] {
            let case = format!("{} {id}", scratch.name());
            let task = match id {
                "tied" => Waits::new(id).tied("main-b", upload()),
                _ => Waits::new(id).of(&revision),
            };
            task.put(store.as_ref()).await;
            main.begin_anew();
            main.gate.hold_call("finish_task");
            let before = main.calls("finish_task");
            let gate = &main.gate;
            let cancel = async {
                let finishing = || {
                    let lines = gate.lines();
                    let finishes = lines.iter().filter(|line| *line == "finish_task");
                    finishes.count() > before
                };
                assert!(wait_within(WAIT, finishing).await, "{case}");
                assert!(
                    store.request_cancel(id).await.unwrap().is_stored(),
                    "{case}"
                );
                gate.release_call();
            };
            tokio::join!(main.clean_up.pass(), cancel);
            let end = ended(store.as_ref(), id).await;
            assert_eq!(end, (CANCELLED, None), "{case}");
        }
    })
    .await;
}

#[tokio::test]
async fn work_of_a_model_or_judge_nobody_knows_fails_and_names_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", JUDGED);
        let store = scratch.store();
        put_stages(store.as_ref(), &["gone"]).await;
        put_stages(store.as_ref(), &["vit"]).await;
        for revision in ["gone", "vit", "not-stored"] {
            let task = Waits::new(&format!("of-{revision}")).of(revision);
            task.put(store.as_ref()).await;
        }
        for judge in ["profiles", "spam"] {
            let task = Waits::judge(&format!("by-{judge}"), judge).of("policy");
            task.put(store.as_ref()).await;
        }

        main.clean().await;
        assert_eq!(
            ended(store.as_ref(), "of-gone").await,
            failed(
                ErrorKind::ModelUnavailable,
                "no instance sharing the database can run the task: model `gone` is not configured on this one"
            ),
            "{name}"
        );
        assert_eq!(
            ended(store.as_ref(), "by-spam").await,
            failed(
                ErrorKind::ModelUnavailable,
                "judge `spam` is not configured on any instance sharing the database"
            ),
            "{name}"
        );
        // A run fails the ones whose revision isn't stored.
        for id in ["of-vit", "of-not-stored", "by-profiles"] {
            assert_eq!(state(store.as_ref(), id).await, QUEUED, "{name} {id}");
        }
    })
    .await;
}

#[tokio::test]
async fn of_two_tasks_of_one_plan_only_the_one_whose_next_model_is_gone_fails() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", JUDGED);
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["gone", "bert"]).await;
        let mut ids: Vec<String> = (0..70).map(|n| format!("t{n:02}")).collect();
        ids.push("z-next".into());
        for id in &ids {
            Waits::new(id).of(&revision).put(store.as_ref()).await;
        }
        for id in &ids[..70] {
            hold(store.as_ref(), id, &main_holder("main-b")).await;
            progress(store.as_ref(), id, "gone").await;
            let freed = Freed::handed_over(Place::Any);
            assert_eq!(store.free(id, id, &freed).await.unwrap(), FreeEnd::Freed);
        }
        scratch.set_queued_at("z-next", SECOND).await;
        for id in &ids[..70] {
            scratch.set_queued_at(id, MINUTE).await;
        }

        main.clean().await;
        let (_, error) = ended(store.as_ref(), "z-next").await;
        assert!(error.unwrap().message.contains("model `gone`"), "{name}");
        for id in &ids[..70] {
            assert_eq!(state(store.as_ref(), id).await, QUEUED, "{name} {id}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_task_whose_model_a_busy_main_knows_waits() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        // Building it can take longer than the ages set below leave.
        let mut main = Main::shared(scratch, "main-a", JUDGED);
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["other"]).await;
        Waits::new("plan").of(&revision).put(store.as_ref()).await;
        Waits::judge("judge", "spam").put(store.as_ref()).await;
        for id in ["plan", "judge"] {
            scratch.set_queued_at(id, 6 * MINUTE).await;
        }
        let knows = Some(r#"{"models":["other"],"judges":["spam"]}"#);
        put_main(store.as_ref(), "main-b", "p1", knows).await;
        scratch.set_last_seen("main-b", 290 * SECOND).await;
        main.clean().await;
        for id in ["plan", "judge"] {
            assert_eq!(state(store.as_ref(), id).await, QUEUED, "{name} {id}");
        }

        scratch.set_last_seen("main-b", JUST_OVER_GONE).await;
        main.begin_anew();
        main.contact.connected_since(Instant::now() - 299 * SECOND);
        main.clean().await;
        assert_eq!(state(store.as_ref(), "plan").await, QUEUED, "{name}");
        main.contact.connected_since(Instant::now() - 5 * MINUTE);
        main.clean().await;
        for id in ["plan", "judge"] {
            let (_, error) = ended(store.as_ref(), id).await;
            assert_eq!(error.unwrap().kind, ErrorKind::ModelUnavailable, "{name}");
        }
    })
    .await;
}

#[tokio::test]
async fn while_what_a_main_can_run_cant_be_read_no_task_fails_for_a_model() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let revision = put_stages(store.as_ref(), &["other"]).await;
    Waits::new("plan").of(&revision).put(store.as_ref()).await;
    let sent = Waits::new("upload").tied("main-c", upload());
    sent.put(store.as_ref()).await;
    put_main(store.as_ref(), "main-b", "p1", None).await;
    let mut main = Main::shared(&scratch, "main-a", CLASSIFY);
    let (logs, _guard) = Logs::capture(tracing::Level::WARN);
    main.clean().await;
    main.clean().await;
    assert_eq!(state(store.as_ref(), "plan").await, QUEUED);
    // Who is gone doesn't depend on it.
    assert_eq!(state(store.as_ref(), "upload").await, FAILED);
    assert_eq!(logs.lines("main-b").len(), 1, "{:?}", logs.lines(""));
}

#[tokio::test]
async fn a_model_gone_from_the_only_main_fails_its_tasks_at_once_on_sqlite() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::new(&scratch, "main-a", CLASSIFY);
    main.contact.connected(false);
    let store = scratch.store();
    let revision = put_stages(store.as_ref(), &["gone"]).await;
    for n in 0..3 {
        let task = Waits::new(&format!("t{n}")).of(&revision);
        task.put(store.as_ref()).await;
    }
    main.clean_up.pass().await;
    for n in 0..3 {
        assert_eq!(state(store.as_ref(), &format!("t{n}")).await, FAILED);
    }
}

#[tokio::test]
async fn what_nobody_knows_is_looked_for_once_in_50_s() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::new(&scratch, "main-a", CLASSIFY);
    let mut looks = Vec::new();
    for _ in 0..8 {
        main.clean().await;
        looks.push(main.calls("waiting_kinds"));
        tokio::time::pause();
        tokio::time::advance(10 * SECOND).await;
        tokio::time::resume();
    }
    assert_eq!(looks, [1, 1, 1, 1, 1, 2, 2, 2]);
}

#[tokio::test]
async fn two_passes_at_once_end_each_task_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["gone"]).await;
        let mut a = Main::shared(scratch, "main-a", JUDGED);
        let mut c = Main::shared(scratch, "main-c", JUDGED);
        for main in [&a, &c] {
            main.node.start().await.unwrap();
        }
        for round in 0..10 {
            let id = |kind: &str| format!("{kind}-{round}");
            for kind in ["cancelled", "overdue", "lapsed", "crashed", "unknown"] {
                let task = Waits::new(&id(kind)).of(&revision);
                task.put(store.as_ref()).await;
            }
            for kind in ["judge", "held"] {
                let judge = Waits::judge(&id(kind), "profiles");
                judge.put(store.as_ref()).await;
            }
            hold(store.as_ref(), &id("held"), &helper()).await;
            scratch.pass_deadline(&id("held"), 31 * SECOND).await;
            let sent = Waits::new(&id("tied")).tied("main-b", upload());
            sent.put(store.as_ref()).await;
            assert!(
                store
                    .request_cancel(&id("cancelled"))
                    .await
                    .unwrap()
                    .is_stored()
            );
            scratch.pass_deadline(&id("overdue"), SECOND).await;
            scratch.pass_deadline(&id("judge"), SECOND).await;
            crash_twice(store.as_ref(), &id("crashed")).await;
            for kind in ["lapsed", "crashed"] {
                lapse(scratch, &id(kind)).await;
            }
            // They look for unknown models at once.
            a.begin_anew();
            c.begin_anew();
            tokio::join!(a.clean(), c.clean());

            for kind in [
                "cancelled", "overdue", "judge", "held", "tied", "crashed", "unknown",
            ] {
                let (state, _) = ended(store.as_ref(), &id(kind)).await;
                let expected = if kind == "cancelled" {
                    CANCELLED
                } else {
                    FAILED
                };
                assert_eq!(state, expected, "{} {}", scratch.name(), id(kind));
            }
            let lapsed = store.get_task(&id("lapsed")).await.unwrap().unwrap();
            // It ends when a look for unknown models comes after its lapse.
            assert!(
                [QUEUED, FAILED].contains(&lapsed.state),
                "{:?}",
                lapsed.state
            );
            assert_eq!(lapsed.attempts, 1, "{}", scratch.name());
            let misses = a.counts().2 + c.counts().2;
            assert_eq!(misses, 2 * (round + 1), "{}", scratch.name());
        }
    })
    .await;
}

#[tokio::test]
async fn a_task_that_somebody_ended_since_the_look_stays_as_it_ended() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["gone"]).await;
        let mut first = Main::shared(scratch, "main-a", JUDGED);
        let mut late = Main::shared(scratch, "main-c", JUDGED);
        for main in [&first, &late] {
            main.node.start().await.unwrap();
        }
        let (logs, _guard) = Logs::capture(tracing::Level::WARN);
        for look in [
            "cancelled_waiting", "overdue", "lapsed", "tied_to_gone", "waiting_of",
        ] {
            let id = |kind: &str| format!("{kind}-{look}");
            let mut plan = Waits::new(&id("plan")).of(&revision);
            if look == "tied_to_gone" {
                plan = plan.tied("main-b", upload());
            }
            plan.put(store.as_ref()).await;
            Waits::judge(&id("judge"), "profiles")
                .put(store.as_ref())
                .await;
            match look {
                "cancelled_waiting" => {
                    for kind in ["plan", "judge"] {
                        assert!(store.request_cancel(&id(kind)).await.unwrap().is_stored());
                    }
                }
                "overdue" => {
                    hold(store.as_ref(), &id("judge"), &helper()).await;
                    for kind in ["plan", "judge"] {
                        scratch.pass_deadline(&id(kind), 31 * SECOND).await;
                    }
                }
                "lapsed" => {
                    for kind in ["plan", "judge"] {
                        crash_twice(store.as_ref(), &id(kind)).await;
                        lapse(scratch, &id(kind)).await;
                    }
                }
                _ => store.delete_task(&id("judge")).await.map(drop).unwrap(),
            }
            first.begin_anew();
            late.begin_anew();
            late.gate.shut_after(look, true);
            let gate = &late.gate;
            let meanwhile = async {
                assert!(wait_within(WAIT, || gate.is_shut()).await, "{name} {look}");
                first.clean().await;
                gate.open();
            };
            tokio::join!(late.clean_up.pass(), meanwhile);

            let (plan, _) = ended(store.as_ref(), &id("plan")).await;
            assert!(plan.is_terminal(), "{name} {look}");
        }
        assert_eq!(first.counts(), (2, 1, 1), "{name}");
        assert_eq!(late.counts(), (0, 0, 0), "{name}");
        assert_eq!(logs.lines(""), [""; 0], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_task_that_cant_be_read_doesnt_stop_the_pass() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["vit", "gone"]).await;
        for id in ["a-row", "b-results", "c-next", "d-row"] {
            Waits::new(id).of(&revision).put(store.as_ref()).await;
        }
        for id in ["b-results", "c-next"] {
            hold(store.as_ref(), id, &main_holder("main-b")).await;
            progress(store.as_ref(), id, "vit").await;
            scratch.expire_lease(id, SECOND).await;
        }
        scratch.break_results("b-results").await;
        for id in ["a-row", "d-row"] {
            assert!(store.request_cancel(id).await.unwrap().is_stored());
            scratch.break_task(id).await;
        }
        let (logs, _guard) = Logs::capture(tracing::Level::WARN);
        main.clean().await;
        main.begin_anew();
        main.clean().await;
        // The next look for unknown models finds it again.
        tokio::time::pause();
        tokio::time::advance(MINUTE).await;
        tokio::time::resume();
        main.clean().await;
        assert_eq!(main.calls("waiting_kinds"), 3, "{name}");
        assert_eq!(state(store.as_ref(), "c-next").await, FAILED, "{name}");
        assert_eq!(state(store.as_ref(), "b-results").await, QUEUED, "{name}");
        // Each once per task and process: the store's here, and once for each
        // of the two clean-ups.
        for (id, lines) in [("a-row", 1), ("d-row", 1), ("b-results", 2)] {
            let found = logs.lines(id);
            assert_eq!(found.len(), lines, "{name} {id}: {found:?}");
        }
        // The database answered, so the contact goes on.
        assert!(main.contact.settled(HOUR), "{name}");
        let dump = scratch.dump().await;
        assert_eq!(dump.rows_with("nowhere").tables["tasks"].len(), 2, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_task_that_only_the_look_can_read_keeps_no_lapse_from_being_freed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        for id in ["damaged", "lapsed"] {
            Waits::new(id).put(store.as_ref()).await;
        }
        assert!(store.request_cancel("damaged").await.unwrap().is_stored());
        scratch.break_created_at("damaged").await;
        lapse(scratch, "lapsed").await;
        let (logs, _guard) = Logs::capture(tracing::Level::WARN);
        for _ in 0..3 {
            main.clean().await;
        }
        assert_eq!(state(store.as_ref(), "lapsed").await, QUEUED, "{name}");
        assert!(main.contact.settled(HOUR), "{name}");
        let lines = logs.lines("damaged");
        assert_eq!(lines.len(), 1, "{name}: {lines:?}");
        // It stays as it is.
        let found = store.cancelled_waiting(None, 10).await.unwrap().tasks;
        let found: Vec<_> = found.iter().map(|task| task.id.as_str()).collect();
        assert_eq!(found, ["damaged"], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_main_whose_row_cant_be_read_keeps_no_lapse_from_being_freed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let mut main = Main::shared(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        Waits::new("lapsed").put(store.as_ref()).await;
        lapse(scratch, "lapsed").await;
        let sent = Waits::new("upload").tied("main-c", upload());
        sent.put(store.as_ref()).await;
        put_main(store.as_ref(), "main-b", "p1", KNOWS_NOTHING).await;
        scratch.break_node("main-b").await;
        let (logs, _guard) = Logs::capture(tracing::Level::WARN);
        main.node.write().await.unwrap();
        for _ in 0..3 {
            main.clean().await;
        }
        assert_eq!(state(store.as_ref(), "lapsed").await, QUEUED, "{name}");
        assert!(main.contact.settled(HOUR), "{name}");
        // Who is gone can't be told.
        assert_eq!(state(store.as_ref(), "upload").await, QUEUED, "{name}");
        for kind in ["MainGone", "NobodyKnows"] {
            let lines = logs.lines(kind);
            assert_eq!(lines.len(), 1, "{name}: {lines:?}");
        }
    })
    .await;
}

#[tokio::test]
async fn two_hundred_tasks_of_each_kind_are_handled_without_waiting_for_the_timer() {
    const TASKS: usize = 200;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let revision = put_stages(store.as_ref(), &["gone"]).await;
        let id = |kind: &str, n: usize| format!("{kind}-{n:03}");
        for n in 0..TASKS {
            for kind in ["cancelled", "overdue", "lapsed"] {
                Waits::new(&id(kind, n)).put(store.as_ref()).await;
            }
            let task = Waits::new(&id("unknown", n)).of(&revision);
            task.put(store.as_ref()).await;
            let task = Waits::new(&id("tied", n)).tied("main-b", upload());
            task.put(store.as_ref()).await;
            assert!(
                store
                    .request_cancel(&id("cancelled", n))
                    .await
                    .unwrap()
                    .is_stored()
            );
            scratch.pass_deadline(&id("overdue", n), SECOND).await;
        }
        for n in 0..TASKS {
            lapse(scratch, &id("lapsed", n)).await;
        }
        let main = Main::new(scratch, "main-a", CLASSIFY);
        let pass = main.clean_up.every(HOUR).spawn();
        let deadline = Instant::now() + 2 * MINUTE;
        loop {
            let counts = store.count_tasks_by_state().await.unwrap();
            let of = |state| {
                counts
                    .iter()
                    .find(|(s, _)| *s == state)
                    .map_or(0, |(_, n)| *n)
            };
            if (of(CANCELLED), of(FAILED), of(QUEUED)) == (200, 600, 200) {
                break;
            }
            assert!(Instant::now() < deadline, "{}: {counts:?}", scratch.name());
            tokio::time::sleep(SECOND / 20).await;
        }
        pass.abort();
    })
    .await;
}

#[tokio::test]
async fn tasks_that_stay_dont_keep_the_passes_going() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::new(&scratch, "main-a", CLASSIFY);
    let store = scratch.store();
    for n in 0..150 {
        let id = format!("t{n}");
        Waits::new(&id).put(store.as_ref()).await;
        lapse(&scratch, &id).await;
    }
    // None of them may be freed yet.
    main.contact.connected_since(Instant::now());
    let mut passes = 1;
    while main.clean_up.pass().await {
        passes += 1;
    }
    assert_eq!((passes, main.calls("lapsed")), (3, 3));
}

#[tokio::test]
async fn a_database_that_doesnt_answer_ends_the_pass_and_the_contact() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::new(&scratch, "main-a", CLASSIFY);
    main.gate.shut();
    let before = main.gate.calls();
    tokio::time::pause();
    assert!(!main.clean_up.pass().await);
    tokio::time::resume();
    assert_eq!(main.gate.calls() - before, 1);
    assert!(!main.contact.settled(Duration::ZERO));
    main.gate.open();
    assert!(!main.clean_up.pass().await);
    assert!(main.contact.settled(Duration::ZERO));
}

#[tokio::test]
async fn a_look_that_keeps_failing_is_logged_once_and_stops_no_other_kind() {
    let scratch = Scratch::sqlite().await;
    let mut main = Main::shared(&scratch, "main-a", CLASSIFY);
    let store = scratch.store();
    for id in ["first", "second"] {
        Waits::new(id).put(store.as_ref()).await;
    }
    let (logs, _guard) = Logs::capture(tracing::Level::WARN);
    for id in ["first", "second"] {
        main.contact.connected_since(Instant::now() - HOUR);
        main.gate.fail_call("nodes", 0, 1);
        assert!(store.request_cancel(id).await.unwrap().is_stored());
        assert!(!main.clean_up.pass().await);
        assert_eq!(state(store.as_ref(), id).await, CANCELLED);
    }
    let lines = logs.lines("could not go on");
    assert_eq!(lines.len(), 1, "{lines:?}");
}

#[tokio::test]
async fn a_main_that_delivers_sends_the_event_of_what_it_ended() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut main = Main::new(scratch, "main-a", CLASSIFY);
        let store = scratch.store();
        let sink = Arc::new(Recorder::default());
        main.deliver_to(Arc::clone(&sink));
        Waits::new("hooked").put(store.as_ref()).await;
        scratch.pass_deadline("hooked", SECOND).await;
        main.clean().await;
        let sent = || !sink.finished("hooked").is_empty();
        assert!(wait_within(WAIT, sent).await, "{}", scratch.name());
        assert_eq!(sink.finished("hooked"), [FAILED], "{}", scratch.name());
    })
    .await;
}
