//! The handle's load sampler.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use apollo_domain::Input;
use apollo_domain::subject::{Subject, SubjectField};
use apollo_domain::task::{RunProfile, Task, TaskKind, TaskState, WorkClass};
use apollo_storage::OwnerScope;
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use tokio::time::Instant;

use super::fixture::{Tiny, classify};
use crate::dto::{Database, ModelLoad, Preload};
use crate::lifecycle::{Engine, Lifecycle};
use crate::load_signal::{BulkLoad, LoadSnapshot, Sampler};
use crate::submit::JudgeSubmission;
use crate::testing::config::{CLASSIFY, JUDGED, ORDERED, policy_with};
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{HeldLoad, judging, secret, secret_accepted, wait_within};

const WAIT: Duration = Duration::from_secs(60);

/// Waits for a load sample for which `done` holds, and returns it.
async fn sample_until(
    lifecycle: &Lifecycle, done: impl Fn(&LoadSnapshot) -> bool,
) -> Arc<LoadSnapshot> {
    tokio::time::timeout(WAIT, async {
        loop {
            let load = lifecycle.load();
            if done(&load) {
                return load;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no such load sample: {:?}", lifecycle.load()))
}

fn vit(load: &LoadSnapshot) -> &ModelLoad {
    load.models.iter().find(|m| m.label == "vit").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_handle_samples_its_load_at_once_and_counts_its_tasks_and_a_held_preload() {
    let tiny = Tiny::new();
    let pinned = CLASSIFY.replace("[models.vit]", "[models.vit]\nkeep_in_memory = true");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let config = Arc::new(tiny.config(scratch, &pinned));
        let store = apollo_storage::store::open(&config.database).await.unwrap();
        let shared = store.several_mains();
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        let held = HeldLoad::new("vit");
        let engine = engine_with_load_hook(
            config,
            store,
            None,
            "node".into(),
            lifecycle.clone(),
            held.hook(),
        );

        // The first sample is there as the handle is built.
        let load = lifecycle.load();
        assert!(load.sampled_at.is_some(), "{name}");
        assert_eq!(load.in_flight, 0, "{name}");
        assert_eq!(load.generation, 1, "{name}");
        assert!(vit(&load).pinned, "{name}");
        assert_eq!(vit(&load).preload, Preload::Loading, "{name}");
        match load.database {
            Database::NotShared => assert!(!shared, "{name}"),
            Database::Ok { .. } => assert!(shared, "{name}"),
            Database::Stale { .. } => panic!("{name}: stale at start"),
        }

        // A task waiting for the held load counts, overall and for its model.
        let id = classify(&engine, "classify", &[]).await;
        let load = sample_until(&lifecycle, |load| load.in_flight == 1).await;
        assert_eq!(vit(&load).admitted, 1, "{name}");
        assert_eq!(vit(&load).preload, Preload::Loading, "{name}");
        // The preload reaches the held hook on its own task.
        assert!(wait_within(WAIT, || held.held() >= 1).await, "{name}");

        held.release();
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        let load = sample_until(&lifecycle, |load| {
            load.in_flight == 0 && vit(load).preload == Preload::Loaded
        })
        .await;
        assert_eq!(vit(&load).admitted, 0, "{name}");
        engine.inspect().idle().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sampled_load_counts_each_admitted_task_overall_and_for_each_of_its_models() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let toml = format!("{CLASSIFY}{ORDERED}");
    let config = Arc::new(tiny.config(&scratch, &toml));
    let engine = Engine::new(config, scratch.store(), None).unwrap();
    let admission = engine.inner.scheduler.admission();
    let enter = |id: &str, models: &[&str]| {
        let models: Vec<_> = models.iter().map(ToString::to_string).collect();
        admission.enter(id, "claim", WorkClass::Interactive, None, &models);
    };
    enter("vit-only", &["vit"]);
    enter("both", &["vit", "zeta"]);
    // A model a reload removed while one of its tasks still runs.
    enter("gone", &["gone"]);
    let started = std::time::Instant::now();
    let counts = |load: &LoadSnapshot| {
        let mut counts: Vec<(String, usize)> = load
            .models
            .iter()
            .map(|m| (m.label.clone(), m.admitted))
            .collect();
        counts.sort();
        counts
    };
    let mut sampler = Sampler::default();

    let load = sampler.sample(engine.load_inputs(None, started), Instant::now());
    assert_eq!(load.in_flight, 3);
    assert_eq!(
        counts(&load),
        [
            ("alpha".to_string(), 0),
            ("vit".to_string(), 2),
            ("zeta".to_string(), 1)
        ]
    );

    assert!(admission.release("vit-only"));
    let load = sampler.sample(engine.load_inputs(None, started), Instant::now());
    assert_eq!(load.in_flight, 2);
    assert_eq!(
        counts(&load),
        [
            ("alpha".to_string(), 0),
            ("vit".to_string(), 1),
            ("zeta".to_string(), 1)
        ]
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_load_and_the_status_never_count_a_task_overall_but_not_for_its_model() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let config = Arc::new(tiny.config(&scratch, CLASSIFY));
    let engine = Engine::new(config, scratch.store(), None).unwrap();
    let started = std::time::Instant::now();
    let done = AtomicBool::new(false);
    let torn = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                let admission = engine.inner.scheduler.admission();
                admission.enter("t", "claim", WorkClass::Interactive, None, &["vit".into()]);
                admission.release("t");
            }
        });
        let torn = (0..2_000).find_map(|_| {
            let load = engine.load_inputs(None, started);
            let status = engine.status();
            [
                ("load", load.in_flight, load.models[0].admitted),
                ("status", status.in_flight, status.models[0].admitted),
            ]
            .into_iter()
            .find(|(_, overall, vit)| overall != vit)
        });
        done.store(true, Ordering::Relaxed);
        torn
    });
    assert_eq!(torn, None);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_model_whose_preload_failed_samples_as_failed() {
    let tiny = Tiny::new();
    let pinned = CLASSIFY.replace("[models.vit]", "[models.vit]\nkeep_in_memory = true");
    let scratch = Scratch::sqlite().await;
    let config = Arc::new(tiny.config(&scratch, &pinned));
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = engine_with_load_hook(
        config,
        store,
        None,
        "node".into(),
        lifecycle.clone(),
        |_: &str| panic!("the load fails"),
    );
    engine.preloads_attempted().await;
    let load = sample_until(&lifecycle, |load| vit(load).preload != Preload::Loading).await;
    assert_eq!(vit(&load).preload, Preload::Failed);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_database_that_fails_from_the_start_goes_stale_after_five_seconds() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let config = Arc::new(tiny.config(&scratch, CLASSIFY));
    let (stalled, gate) = Stalled::new_shared(scratch.store());
    // No call answers: only the failure below counts.
    gate.shut();
    let engine = Engine::new(config, Arc::new(stalled), None).unwrap();
    let started = std::time::Instant::now();
    let mut sampler = Sampler::default();

    // In touch until a call finishes.
    let load = sampler.sample(engine.load_inputs(None, started), Instant::now());
    assert_eq!(load.database.name(), "ok");

    engine.inner.scheduler.contact().connected(false);
    let load = sampler.sample(engine.load_inputs(None, started), Instant::now());
    assert_eq!(load.database.name(), "ok");
    // Out of touch for 5 s, well within two leases of the start.
    tokio::time::sleep(Duration::from_millis(5100)).await;
    let load = sampler.sample(engine.load_inputs(None, started), Instant::now());
    assert_eq!(load.database.name(), "stale");

    gate.open();
    engine.shutdown().await;
}

/// Stores the Classify `id` of `class` at `place`, where it waits.
async fn plant(store: &dyn Storage, id: &str, class: WorkClass, place: &str) {
    let mut task = Task::new(id, TaskKind::Classify, "rev", RunProfile::Normal, None);
    task.class = class;
    task.place = place.parse().unwrap();
    store
        .create_plain(&task, Input::Text("text".into()), None)
        .await;
}

/// The main `node` of `[app]` with `app` over `store`, which takes nothing
/// from the line, as it hasn't recovered.
fn idle_main(tiny: &Tiny, scratch: &Scratch, app: &str, store: Arc<dyn Storage>) -> Engine {
    let toml = format!("[app]\nmax_memory = \"0\"\n{app}\n{CLASSIFY}");
    let config = Arc::new(tiny.config(scratch, &toml));
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    engine_with_load_hook(config, store, None, "node".into(), lifecycle, |_: &str| {})
}

#[tokio::test(flavor = "multi_thread")]
async fn the_weight_counts_waiting_work_a_main_may_run_and_none_that_only_a_helper_place_runs() {
    use WorkClass::{Bulk, Interactive};
    let tiny = Tiny::new();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        for n in 0..1000 {
            plant(&*store, &format!("gpu-{n}"), Interactive, "only:gpu").await;
        }
        let limited = idle_main(&tiny, scratch, "max_pending = 16", scratch.store());
        let slots = "max_pending = 0\nmax_concurrent = 16";
        let unlimited = idle_main(&tiny, scratch, slots, scratch.store());
        // `(utilization, weight, interactive and bulk tasks that wait)` of a
        // first sample.
        let load = async |engine: &Engine| {
            engine
                .inner
                .scheduler
                .line_counts()
                .refresh()
                .await
                .unwrap();
            let inputs = engine.load_inputs(None, std::time::Instant::now());
            let load = Sampler::default().sample(inputs, Instant::now());
            let waiting = (load.slots_waiting, load.bulk.waiting);
            (load.utilization, load.weight(true), waiting)
        };
        for engine in [&limited, &unlimited] {
            assert_eq!(load(engine).await, (0.0, 100, (0, 0)), "{name}");
        }

        for place in ["any", "main", "prefer:gpu", "only:node"] {
            plant(&*store, place, Interactive, place).await;
            plant(&*store, &format!("bulk-{place}"), Bulk, place).await;
        }
        plant(&*store, "elsewhere", Interactive, "only:other-main").await;
        for engine in [&limited, &unlimited] {
            assert_eq!(load(engine).await, (0.25, 75, (4, 4)), "{name}");
        }
        // And with a run here.
        let admission = limited.inner.scheduler.admission();
        admission.enter("run", "claim", Interactive, None, &["vit".into()]);
        assert_eq!(load(&limited).await, (0.3125, 70, (4, 4)), "{name}");
        limited.shutdown().await;
        unlimited.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_weight_keeps_its_last_count_while_the_database_is_away() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new_shared(scratch.store());
    let engine = idle_main(&tiny, &scratch, "max_pending = 4", Arc::new(stalled));
    let started = std::time::Instant::now();
    let mut sampler = Sampler::default();
    let mut load = || sampler.sample(engine.load_inputs(None, started), Instant::now());
    for id in ["t1", "t2"] {
        plant(&*scratch.store(), id, WorkClass::Interactive, "any").await;
    }
    engine
        .inner
        .scheduler
        .line_counts()
        .refresh()
        .await
        .unwrap();
    let before = load();
    assert_eq!((before.utilization, before.weight(true)), (0.5, 50));

    // The line grows unseen, and no count answers any more.
    plant(&*scratch.store(), "t3", WorkClass::Interactive, "any").await;
    gate.shut();
    engine.inner.scheduler.contact().connected(false);
    assert_eq!(load().weight(true), 50);
    tokio::time::sleep(Duration::from_millis(5100)).await;
    let away = load();
    assert_eq!((away.utilization, away.slots_waiting), (0.5, 2));
    // The contact says the rest.
    assert_eq!((away.database.name(), away.weight(true)), ("stale", 1));

    gate.open();
    engine.shutdown().await;
}

/// Asks the judge `profiles` about one text, to be answered within `deadline`
/// seconds; the task's id.
async fn judge(engine: &Engine, deadline: Option<u32>) -> String {
    let submission = JudgeSubmission {
        judge: "profiles".parse().unwrap(),
        subject_key: "user-1".to_string().try_into().unwrap(),
        subject: Subject {
            fields: vec![SubjectField {
                name: "bio".parse().unwrap(),
                text: "a bio".into(),
            }],
            ..Subject::default()
        },
        metadata: BTreeMap::new(),
        passthrough: BTreeMap::new(),
        request_id: None,
        deadline_seconds: deadline,
    };
    let judged = engine.judge(submission, None, &OwnerScope::All).await;
    judged.unwrap().id
}

#[tokio::test(flavor = "multi_thread")]
async fn the_load_shows_the_judges_as_the_status_does_and_their_misses_outlive_a_reload() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let one_slot = format!("[app]\nmax_concurrent = 1\n{JUDGED}\nmax_queued = 7\n");
    let config = tiny.config(&scratch, &one_slot);
    let (store, gate) = Stalled::new(scratch.store());
    let engine = judging(config.clone(), Arc::new(store), secret("1"));
    secret_accepted(&engine).await;
    engine.recover().await.unwrap();
    let started = std::time::Instant::now();
    let load = || Sampler::default().sample(engine.load_inputs(None, started), Instant::now());
    // `(queued, running, deadline misses)`, the same in both.
    let counts = || {
        let (load, status) = (load(), engine.status());
        assert_eq!(load.judges.len(), 1);
        let judge = &load.judges[0];
        let of_status = &status.judges[0];
        assert_eq!((judge.max_queued, of_status.max_queued), (7, 7));
        let counts = (judge.queued, judge.running, judge.deadline_misses);
        let shown = (
            of_status.queued,
            of_status.running,
            of_status.deadline_misses,
        );
        (counts == shown).then_some(counts)
    };
    assert_eq!(counts(), Some((0, 0, 0)));

    gate.hold_call("results");
    // Longer than until the next count.
    let late = judge(&engine, Some(4)).await;
    // Held before it is judged, it neither waits nor is it being judged.
    let unfinished = || {
        let of_status = engine.status().judges[0].unfinished;
        (load().judges[0].unfinished, of_status)
    };
    let held = || unfinished() == (1, 1) && counts() == Some((0, 0, 0));
    assert!(wait_within(WAIT, held).await);
    assert!(wait_within(WAIT, || counts() == Some((0, 0, 1))).await);

    gate.hold_call("finish_task");
    let task = engine.wait_for(&late, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Failed);
    let first = judge(&engine, None).await;
    assert!(wait_within(WAIT, || counts() == Some((0, 1, 1))).await);
    let second = judge(&engine, None).await;
    assert!(wait_within(WAIT, || load().bulk.slots_waiting == 1).await);
    assert_eq!(counts(), Some((1, 1, 1)));
    let held = load();
    assert_eq!(held.judges, engine.status().judges);
    let bulk = BulkLoad {
        in_flight: 0,
        waiting: 0,
        max_pending: engine.live().max_pending_bulk,
        slots_busy: 1,
        slots_waiting: 1,
    };
    assert_eq!((held.bulk, held.in_flight), (bulk, 0));

    let mut changed = config;
    let policy = policy_with("severity = 50", "severity = 55");
    let profiles = changed.judges.get_mut("profiles").unwrap();
    profiles.set_policy_text(policy);
    engine.reload(changed).await.unwrap();
    assert_ne!(
        load().judges[0].policy_revision,
        held.judges[0].policy_revision
    );
    assert_eq!(counts(), Some((1, 1, 1)));

    gate.release_call();
    for id in [first, second] {
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed);
    }
    assert!(wait_within(WAIT, || counts() == Some((0, 0, 1))).await);
    engine.shutdown().await;
}

#[tokio::test]
async fn the_load_shows_bulk_tasks_apart_and_no_judge_without_any_configured() {
    let tiny = Tiny::new();
    for limit in [0, 5] {
        let scratch = Scratch::sqlite().await;
        let toml = format!("[app]\nmax_pending_bulk = {limit}\n{CLASSIFY}");
        let config = Arc::new(tiny.config(&scratch, &toml));
        let engine = Engine::new(config, scratch.store(), None).unwrap();
        let admission = engine.inner.scheduler.admission();
        admission.enter("bulk", "claim", WorkClass::Bulk, None, &["vit".into()]);
        let inputs = engine.load_inputs(None, std::time::Instant::now());
        let load = Sampler::default().sample(inputs, Instant::now());
        let bulk = BulkLoad {
            in_flight: 1,
            max_pending: limit,
            ..BulkLoad::default()
        };
        assert_eq!((load.bulk, load.in_flight), (bulk, 0));
        assert_eq!(load.judges, []);
        engine.shutdown().await;
    }
}
