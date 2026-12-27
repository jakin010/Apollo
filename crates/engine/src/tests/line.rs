//! Work in the line, through the handle: what waits and what is held, whose
//! turn it is, a take or a store that crosses something else, and the end time
//! of a Classify.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{ErrorKind, Input, TaskState};
use apollo_storage::store::Storage;

use crate::Submitted;
use crate::error::EngineError;
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::config_in;
use crate::testing::held_load::{HeldLoad, engine_with_load_hook};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::Recorder;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{until, wait_within};

const WAIT: Duration = Duration::from_secs(60);

/// One slot, and three models whose loads a test can hold.
const ONE_SLOT: &str = r#"
    [app]
    max_concurrent = 1

    [models.first]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
    [models.second]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
    [models.third]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
"#;

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

fn config(folders: &TinyFolders, scratch: &Scratch) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), ONE_SLOT);
    config.database = scratch.database();
    config
}

/// The main `name` over `config` on `store`, its events going to `sink` and its
/// loads waiting for `held`. It takes nothing from the line before it recovers.
fn main_on<const N: usize>(
    name: &str, config: Config, store: Arc<dyn Storage>, sink: Option<&Arc<Recorder>>,
    held: [&HeldLoad; N],
) -> Engine {
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let hooks = held.map(HeldLoad::hook);
    let hook = move |label: &str| hooks.iter().for_each(|hook| hook(label));
    let sink = sink.map(|sink| Arc::clone(sink) as _);
    engine_with_load_hook(Arc::new(config), store, sink, name.into(), lifecycle, hook)
}

/// Classify of a text, which any main can read, with `model`, under
/// `request_id` when given.
async fn submit(
    engine: &Engine, model: &str, request_id: Option<&str>,
) -> Result<Submitted, EngineError> {
    let submission = ClassifySubmission {
        plan: PlanChoice::Models(vec![model.parse().unwrap()]),
        content: Content::Input(Input::Text("a text".into())),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: request_id.map(str::to_string),
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    engine.classify(submission, None).await
}

async fn submitted(engine: &Engine, model: &str) -> String {
    submit(engine, model, None).await.unwrap().id
}

async fn reached(held: &HeldLoad) {
    assert!(wait_within(WAIT, || held.held() > 0).await);
}

async fn state(engine: &Engine, id: &str) -> TaskState {
    engine.inspect().task(id).await.unwrap().state
}

async fn completes(engine: &Engine, id: &str) {
    let task = engine.inspect().finished(id).await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
}

/// Who holds the task `id`: the main's name, without its process.
async fn holder(scratch: &Scratch, id: &str) -> Option<String> {
    let holder = scratch.lease(id).await.0?;
    Some(holder.split_once('/').unwrap().0.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn with_all_slots_of_two_mains_full_a_task_waits_without_a_holder_and_the_first_free_slot_runs_the_oldest()
 {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let backend = scratch.name();
        // One process owns a SQLite file.
        let names = ["main-a", "main-b"].into_iter();
        let count = if scratch.store().several_mains() {
            2
        } else {
            1
        };
        let mut mains = Vec::new();
        for name in names.take(count) {
            let (first, second) = (HeldLoad::new("first"), HeldLoad::new("second"));
            let config = config(&folders, scratch);
            let main = main_on(name, config, scratch.store(), None, [&first, &second]);
            main.recover().await.unwrap();
            let runs = submitted(&main, "first").await;
            reached(&first).await;
            mains.push((name, main, first, second, runs));
        }
        let (_, main, ..) = &mains[0];

        let older = submitted(main, "second").await;
        let newer = submitted(main, "third").await;
        // Longer than a look of the line.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        for id in [&older, &newer] {
            assert_eq!(state(main, id).await, TaskState::Queued, "{backend}");
            assert_eq!(scratch.lease(id).await.0, None, "{backend}");
        }

        // The last main has the first free slot.
        let (name, free, first, ..) = mains.last().unwrap();
        first.release();
        let runs = async || holder(scratch, &older).await.is_some();
        assert!(until(runs).await, "{backend}: the oldest never ran");
        let by = holder(scratch, &older).await;
        assert_eq!(by, Some(format!("main:{name}")), "{backend}");
        assert_eq!(state(free, &older).await, TaskState::Processing);
        assert_eq!(state(free, &newer).await, TaskState::Queued, "{backend}");

        for (_, _, first, second, _) in &mains {
            first.release();
            second.release();
        }
        for (_, main, _, _, runs) in &mains {
            completes(main, runs).await;
        }
        completes(main, &older).await;
        completes(main, &newer).await;
        for (_, main, ..) in &mains {
            main.shutdown().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_task_never_overtakes_an_older_one_that_waits_for_the_same_slot() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let backend = scratch.name();
        let first = HeldLoad::new("first");
        let main = main_on(
            "main-a",
            config(&folders, scratch),
            scratch.store(),
            None,
            [&first],
        );
        // It takes no work from the line yet, so these two find its slot taken.
        let runs = submitted(&main, "second").await;
        completes(&main, &runs).await;
        main.inspect().idle().await;
        let runs = submitted(&main, "first").await;
        reached(&first).await;
        let older = submitted(&main, "first").await;
        first.release();
        completes(&main, &runs).await;
        main.inspect().idle().await;

        // The slot is free, and the older one waits for it.
        let newer = submitted(&main, "third").await;
        for id in [&older, &newer] {
            assert_eq!(state(&main, id).await, TaskState::Queued, "{backend}");
            assert_eq!(scratch.lease(id).await.0, None, "{backend}");
        }
        assert_eq!(main.inspect().runs(), 0, "{backend}");

        main.recover().await.unwrap();
        completes(&main, &older).await;
        completes(&main, &newer).await;
        main.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_taken_at_submit_is_processing_when_the_call_returns() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let backend = scratch.name();
        let first = HeldLoad::new("first");
        let config = config(&folders, scratch);
        let main = main_on("main-a", config, scratch.store(), None, [&first]);
        let id = submitted(&main, "first").await;
        assert_eq!(state(&main, &id).await, TaskState::Processing, "{backend}");
        let by = holder(scratch, &id).await;
        assert_eq!(by.as_deref(), Some("main:main-a"), "{backend}");
        first.release();
        completes(&main, &id).await;
        main.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_mains_report_the_same_line_and_their_own_runs() {
    let folders = folders();
    let Some(scratch) = Scratch::surreal().await else {
        // One process owns a SQLite file.
        return;
    };
    let test = async {
        let mut mains = Vec::new();
        for (name, slots) in [("main-a", 2), ("main-b", 1)] {
            let held = HeldLoad::new("first");
            let mut config = config(&folders, &scratch);
            config.app.max_concurrent = slots;
            config.app.max_pending = 8;
            config.app.max_memory = "0".into();
            let main = main_on(name, config, scratch.store(), None, [&held]);
            main.recover().await.unwrap();
            for _ in 0..slots {
                submitted(&main, "first").await;
            }
            reached(&held).await;
            mains.push((main, held, slots));
        }
        // Three wait, whoever accepted them.
        for at in [0, 1, 1] {
            submitted(&mains[at].0, "second").await;
        }

        for (main, _, slots) in &mains {
            let runs = *slots as usize;
            let shown = || {
                let (status, load) = (main.status(), main.lifecycle().load());
                let of_status = (status.in_flight, status.waiting);
                (of_status, (load.in_flight, load.slots_waiting))
            };
            let both = ((runs, 3), (runs, 3));
            assert!(wait_within(WAIT, || shown() == both).await, "{:?}", shown());
            assert_eq!(main.lifecycle().load().free(), Some(8 - 3 - runs));
            let text = main.metrics_text().await;
            let line = format!("apollo_items_in_flight {runs}");
            assert!(text.lines().any(|l| l == line), "no {line:?} in\n{text}");
        }
        for (_, held, _) in &mains {
            held.release();
        }
        for (main, ..) in &mains {
            main.inspect().idle().await;
            main.shutdown().await;
        }
    };
    scratch.remove_after(test).await;
}

/// Where a take of the line stands when the cancel comes.
#[derive(Debug, Clone, Copy)]
enum Take {
    /// On its way to the database.
    Asked,
    /// Done, its answer still on its way.
    Landed,
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_while_a_task_is_being_taken_ends_it_cancelled_once() {
    let folders = folders();
    for stands in [Take::Asked, Take::Landed] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{}, {stands:?}", scratch.name());
            let (first, second) = (HeldLoad::new("first"), HeldLoad::new("second"));
            let mut config = config(&folders, scratch);
            // A run learns of a cancel at a renewal.
            config.database.lease_secs = 3;
            let (stalled, gate) = Stalled::new(scratch.store());
            let sink = Arc::new(Recorder::default());
            let main = main_on(
                "main-a",
                config,
                Arc::new(stalled),
                Some(&sink),
                [&first, &second],
            );
            main.recover().await.unwrap();
            let runs = submitted(&main, "first").await;
            reached(&first).await;
            let id = submitted(&main, "second").await;
            assert_eq!(state(&main, &id).await, TaskState::Queued, "{case}");

            match stands {
                Take::Asked => gate.hold_call("take"),
                Take::Landed => gate.shut_after("take", true),
            }
            let takes = || gate.lines().iter().filter(|call| *call == "take").count();
            let before = takes();
            first.release();
            assert!(wait_within(WAIT, || takes() > before).await, "{case}");
            let store = scratch.store();
            if matches!(stands, Take::Landed) {
                assert!(wait_within(WAIT, || gate.is_shut()).await, "{case}");
                let held = store.get_task(&id).await.unwrap().unwrap();
                assert_eq!(held.state, TaskState::Processing, "{case}");
            }
            // Through another main.
            assert!(
                store.request_cancel(&id).await.unwrap().is_stored(),
                "{case}"
            );
            gate.release_call();
            gate.open();

            let task = main.inspect().finished(&id).await;
            assert_eq!(task.state, TaskState::Cancelled, "{case}: {task:?}");
            second.release();
            completes(&main, &runs).await;
            main.inspect().idle().await;
            assert_eq!(sink.finished(&id), [TaskState::Cancelled], "{case}");
            main.shutdown().await;
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_submit_that_timed_out_but_landed_is_one_task() {
    let folders = folders();
    for with_claim in [true, false] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{}, with a claim: {with_claim}", scratch.name());
            let first = HeldLoad::new("first");
            let (stalled, gate) = Stalled::new(scratch.store());
            let mut config = config(&folders, scratch);
            config.database.timeout = 2;
            let main = main_on("main-a", config, Arc::new(stalled), None, [&first]);
            main.recover().await.unwrap();
            if !with_claim {
                submitted(&main, "first").await;
                reached(&first).await;
            }
            // The line holds the free slot only while it looks, once a second.
            tokio::time::sleep(Duration::from_millis(300)).await;

            gate.shut_after("store_task", true);
            let lost = submit(&main, "second", Some("r")).await.unwrap_err();
            assert!(lost.is_storage_timeout(), "{case}: {lost:?}");
            let store = scratch.store();
            let landed = store.task_by_request(None, "r").await.unwrap();
            let id = landed.expect("the task landed").task_id;
            let stored = store.get_task(&id).await.unwrap().unwrap();
            let expected = if with_claim {
                TaskState::Processing
            } else {
                TaskState::Queued
            };
            assert_eq!(stored.state, expected, "{case}");
            gate.open();

            let repeat = submit(&main, "second", Some("r")).await.unwrap();
            assert_eq!((repeat.id, repeat.existing), (id.clone(), true), "{case}");
            first.release();
            completes(&main, &id).await;
            assert_eq!(scratch.attempts(&id).await, 0, "{case}: no crash");
            main.shutdown().await;
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_classify_gets_its_end_time_from_the_setting_when_it_was_accepted() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let backend = scratch.name();
        let first = HeldLoad::new("first");
        let with = |max_wait: &str| {
            let mut config = config(&folders, scratch);
            config.app.max_wait = max_wait.into();
            config
        };
        let main = main_on("main-a", with("2h"), scratch.store(), None, [&first]);
        main.recover().await.unwrap();
        let runs = submitted(&main, "first").await;
        reached(&first).await;
        let id = submit(&main, "second", Some("r")).await.unwrap().id;
        let end = async |id: &str| {
            let task = main.inspect().task(id).await.unwrap();
            (task.deadline_at.unwrap(), task.created_at)
        };
        let ends = [end(&runs).await, end(&id).await];
        for (at, created) in ends {
            let length = at - created;
            assert!((7198..=7202).contains(&length), "{backend}: {length} s");
        }

        main.reload(with("5h")).await.unwrap();
        let repeat = submit(&main, "second", Some("r")).await.unwrap();
        assert_eq!(
            (repeat.id, repeat.existing),
            (id.clone(), true),
            "{backend}"
        );
        assert_eq!([end(&runs).await, end(&id).await], ends, "{backend}");
        let (at, created) = end(&submitted(&main, "third").await).await;
        let length = at - created;
        assert!((17998..=18002).contains(&length), "{backend}: {length} s");

        first.release();
        completes(&main, &id).await;
        main.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_task_ends_within_ten_seconds_and_a_running_one_within_forty() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let backend = scratch.name();
        let first = HeldLoad::new("first");
        let sink = Arc::new(Recorder::default());
        let mut config = config(&folders, scratch);
        // Shorter than a config file may say.
        config.app.max_wait = "2s".into();
        let main = main_on("main-a", config, scratch.store(), Some(&sink), [&first]);
        main.recover().await.unwrap();
        let accepted = Instant::now();
        let runs = submitted(&main, "first").await;
        reached(&first).await;
        let waits = submitted(&main, "second").await;
        // Before the first one's end frees the slot, which it would take.
        scratch
            .pass_deadline(&waits, Duration::from_millis(1))
            .await;

        for (id, within, message) in [(&waits, 10, "waited "), (&runs, 40, "cut off at its end")] {
            let task = main.inspect().finished(id).await;
            let took = accepted.elapsed();
            assert_eq!(task.state, TaskState::Failed, "{backend}: {task:?}");
            let error = task.error.unwrap();
            assert_eq!(error.kind, ErrorKind::WaitExpired, "{backend}");
            assert!(error.message.starts_with(message), "{}", error.message);
            // A second for the machine under load.
            let limit = Duration::from_secs(2 + within + 1);
            assert!(took <= limit, "{backend}: {message}{took:?}");
        }
        first.release();
        main.inspect().idle().await;
        for id in [&waits, &runs] {
            let delivered = async || sink.finished(id) == [TaskState::Failed];
            assert!(until(delivered).await, "{backend}: {:?}", sink.finished(id));
        }
        main.shutdown().await;
    })
    .await;
}
