//! The handle's load sampler.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::task::WorkClass;
use tokio::time::Instant;

use super::fixture::{Tiny, classify};
use crate::dto::{Database, ModelLoad, Preload};
use crate::lifecycle::{Engine, Lifecycle};
use crate::load_signal::{LoadSnapshot, Sampler};
use crate::testing::config::{CLASSIFY, ORDERED};
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{HeldLoad, wait_within};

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
        let shared = store.shared();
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
    let admission = &engine.inner.admission;
    let vit_only = admission.admit_resumed(WorkClass::Interactive, &["vit".into()]);
    let _both = admission.admit_resumed(WorkClass::Interactive, &["vit".into(), "zeta".into()]);
    // A model a reload removed while one of its tasks still runs.
    let _gone = admission.admit_resumed(WorkClass::Interactive, &["gone".into()]);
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

    drop(vit_only);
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
                drop(
                    engine
                        .inner
                        .admission
                        .admit_resumed(WorkClass::Interactive, &["vit".into()]),
                );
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

    engine.inner.scheduler.connected(false);
    let load = sampler.sample(engine.load_inputs(None, started), Instant::now());
    assert_eq!(load.database.name(), "ok");
    // Out of touch for 5 s, well within two leases of the start.
    tokio::time::sleep(Duration::from_millis(5100)).await;
    let load = sampler.sample(engine.load_inputs(None, started), Instant::now());
    assert_eq!(load.database.name(), "stale");

    gate.open();
    engine.shutdown().await;
}
