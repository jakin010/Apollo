//! The handle's load samples: the pinned models' first loads, resumed tasks
//! past the limit, bulk work and judges apart, a reload, and memory read only
//! under a cap.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::dto::OwnerScope;

use super::judge::{POLICY, setup, submission};
use crate::dto::{Database, ModelLoad, Preload};
use crate::error::{EngineError, Overload};
use crate::judge::JudgeState;
use crate::lifecycle::{Engine, Lifecycle};
use crate::load_signal::{BulkLoad, LoadSnapshot};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{HeldLoad, judging, ppm, secret, secret_accepted};

const WAIT: Duration = Duration::from_secs(60);

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// A tiny vit `name`, pinned when `pinned`.
fn vit(name: &str, pinned: bool) -> String {
    format!(
        "[models.{name}]\narchitecture = \"vit\"\npath = \"{{models}}/vit\"\n\
         id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\nkeep_in_memory = {pinned}\n"
    )
}

/// The handle over `config` as node `node`, its workers calling `hook`
/// before each load.
async fn engine(
    config: Config, node: &str, hook: impl Fn(&str) + Send + Sync + 'static,
) -> (Engine, Lifecycle) {
    let config = Arc::new(config);
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = engine_with_load_hook(config, store, None, node.into(), lifecycle.clone(), hook);
    (engine, lifecycle)
}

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

fn model<'a>(load: &'a LoadSnapshot, label: &str) -> &'a ModelLoad {
    load.models.iter().find(|m| m.label == label).unwrap()
}

/// Interactive Classify of a tiny image under the plan `classify`; the task's
/// id.
async fn classify(engine: &Engine) -> String {
    classify_as(engine, WorkClass::Interactive).await.unwrap()
}

/// [`classify`] as work of `class`.
async fn classify_as(engine: &Engine, class: WorkClass) -> Result<String, EngineError> {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let submitted = engine.classify(submission, None).await?;
    Ok(submitted.id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_preload_counts_as_attempted() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let toml = format!("{}{}", vit("good", true), vit("gone", true));
    let (engine, lifecycle) = engine(config(&folders, &scratch, &toml), "node", |label| {
        assert_ne!(label, "gone", "the load of `gone` fails");
    })
    .await;

    tokio::time::timeout(WAIT, engine.preloads_attempted())
        .await
        .expect("both pinned models tried to load");
    let status = engine.status();
    let loaded = |label: &str| {
        let model = status.models.iter().find(|m| m.label == label).unwrap();
        model.loaded
    };
    assert!(loaded("good"));
    assert!(!loaded("gone"));
    let load = sample_until(&lifecycle, |load| {
        model(load, "good").preload == Preload::Loaded
    })
    .await;
    assert_eq!(model(&load, "gone").preload, Preload::Failed);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn resumed_tasks_past_the_limit_count_as_full_load() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let limits = |max_pending: usize| {
        let model = CLASSIFY.replace(
            "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n",
            "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n    max_pending = 4\n",
        );
        config(
            &folders,
            &scratch,
            // The memory of the other tests in this process is no load of this one.
            &format!("[app]\nmax_pending = {max_pending}\nmax_memory = \"0\"\n{model}"),
        )
    };

    // Three tasks stored under a limit of 4, given back as their node stops.
    let first = HeldLoad::new("vit");
    let (before, _) = engine(limits(4), "node", first.hook()).await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(classify(&before).await);
    }
    before.hand_back().await;
    first.release();
    drop(before);

    // The node restarts under a limit of 2 and runs all three.
    let held = HeldLoad::new("vit");
    let (engine, lifecycle) = engine(limits(2), "node", held.hook()).await;
    // The first sample is there at once: idle, on SQLite.
    let load = lifecycle.load();
    assert_eq!(
        (load.utilization, load.free(), &load.database),
        (0.0, Some(2), &Database::NotShared)
    );
    assert_eq!(load.weight(true), 100);
    assert_eq!(engine.recover().await.unwrap(), 0);

    // They take their places whatever the limit: 3 of 2.
    let load = sample_until(&lifecycle, |load| load.in_flight == 3).await;
    assert_eq!(
        (load.utilization, load.free(), load.weight(true)),
        (1.0, Some(0), 1)
    );
    assert_eq!(load.degraded(), ["load"]);
    let vit = model(&load, "vit");
    assert_eq!(
        (vit.preload, vit.admitted, vit.max_pending),
        (Preload::Lazy, 3, 4)
    );
    let text = engine.metrics_text().await;
    for line in [
        "apollo_utilization 1",
        "apollo_lb_weight 1",
        "apollo_degraded{reason=\"load\"} 1",
        "apollo_model_utilization{model=\"vit\"} 0.75",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }

    held.release();
    for id in &ids {
        let task = engine.wait_for(id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
    }
    let inspect = engine.inspect();
    inspect.idle().await;
    inspect.in_flight_drops_to_zero().await;
    engine.shutdown().await;
}

/// What the weight and `degraded` come from, and `items` and `slots`.
fn interactive(load: &LoadSnapshot) -> (f64, u32, bool, usize, [usize; 3]) {
    (
        load.utilization,
        load.weight(true),
        load.overloaded,
        load.in_flight,
        [load.slots_total, load.slots_busy, load.slots_waiting],
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn full_bulk_and_judge_limits_leave_the_load_as_when_idle() {
    for max_pending in [4, 0] {
        let (_folders, mut config) = setup(POLICY);
        config.app.max_memory = "0".into();
        config.app.max_pending = max_pending;
        config.app.max_concurrent = 4;
        config.app.max_concurrent_bulk = Some(2);
        config.app.max_pending_bulk = 1;
        config.judges.get_mut("profiles").unwrap().max_queued = 2;
        let store = apollo_storage::store::open(&config.database).await.unwrap();
        let (store, gate) = Stalled::new(store);
        let engine = judging(config, Arc::new(store), secret("1"));
        secret_accepted(&engine).await;
        engine.recover().await.unwrap();
        let lifecycle = engine.lifecycle();
        let idle = interactive(&lifecycle.load());
        assert_eq!(idle, (0.0, 100, false, 0, [4, 0, 0]));

        // A bulk task and a judge run, held as they finish, then one of each
        // waits.
        gate.hold_call("finish_task");
        let mut ids = Vec::new();
        for (waiting, request) in [(0, "first"), (1, "second")] {
            ids.push(classify_as(&engine, WorkClass::Bulk).await.unwrap());
            let judged = engine.judge(submission(request, &[]), None, &OwnerScope::All);
            ids.push(judged.await.unwrap().id);
            sample_until(lifecycle, |load| {
                let running: usize = load.judges.iter().map(|judge| judge.running).sum();
                let bulk = (load.bulk.in_flight, load.bulk.waiting);
                bulk == (1, waiting) && load.bulk.slots_busy == 2 && running == 1
            })
            .await;
        }
        let refused = classify_as(&engine, WorkClass::Bulk).await;
        assert_eq!(overload(refused), Overload::Bulk);
        let refused = engine.judge(submission("third", &[]), None, &OwnerScope::All);
        assert_eq!(overload(refused.await), Overload::Judge);

        let full = sample_until(lifecycle, |load| load.bulk.slots_waiting == 2).await;
        assert_eq!(interactive(&full), idle);
        assert_eq!(full.degraded(), Vec::<&str>::new());
        assert_eq!(model(&full, "vit").admitted, 0);
        let bulk = BulkLoad {
            in_flight: 1,
            waiting: 1,
            max_pending: 1,
            slots_busy: 2,
            slots_waiting: 2,
        };
        assert_eq!(full.bulk, bulk);
        assert_eq!((full.judges[0].queued, full.judges[0].running), (1, 1));

        ids.push(classify(&engine).await);
        let load = sample_until(lifecycle, |load| load.slots_busy == 1).await;
        assert_eq!(interactive(&load), (0.25, 75, false, 1, [4, 1, 0]));
        assert_eq!(model(&load, "vit").admitted, 1);
        assert_eq!(load.bulk, bulk);

        gate.release_call();
        for id in &ids {
            let task = engine.wait_for(id, WAIT).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Completed, "{task:?}");
        }
        engine.shutdown().await;
    }
}

/// Why `refused` was refused.
fn overload<T>(refused: Result<T, EngineError>) -> Overload {
    match refused {
        Err(EngineError::Overloaded { reason, .. }) => reason,
        Err(other) => panic!("not refused by a limit: {other}"),
        Ok(_) => panic!("not refused"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_that_becomes_unavailable_leaves_the_load_and_readiness_as_they_were() {
    let (_folders, mut config) = setup(POLICY);
    config.app.max_memory = "0".into();
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let engine = judging(config, Arc::clone(&store), secret("1"));
    secret_accepted(&engine).await;
    let lifecycle = engine.lifecycle();
    let ready = |load: &LoadSnapshot| load.judges[0].state == JudgeState::Ready;
    let before = sample_until(lifecycle, ready).await;
    assert!(lifecycle.ready() && lifecycle.ready_strict());

    let theirs = secret("2");
    store.replace_secret_id(theirs.id(), "n").await.unwrap();
    assert!(!engine.secret_watch().unwrap().refresh().await.unwrap());
    let after = sample_until(lifecycle, |load| !ready(load)).await;
    assert!(matches!(after.judges[0].state, JudgeState::Unavailable(_)));
    assert_eq!(interactive(&after), interactive(&before));
    assert_eq!(after.degraded(), before.degraded());
    assert!(lifecycle.ready() && lifecycle.ready_strict());
    assert_eq!(lifecycle.weight(), 100);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_shows_in_the_load_sample() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let (engine, lifecycle) = engine(config(&folders, &scratch, CLASSIFY), "node", |_| {}).await;
    let mut next = config(&folders, &scratch, CLASSIFY);
    next.app.port += 1;
    engine.reload(next).await.unwrap();
    let load = sample_until(&lifecycle, |load| load.generation == 2).await;
    assert_eq!(load.restart_required, ["app.port"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_that_settles_the_last_loading_pinned_model_ends_the_wait() {
    let folders = folders();
    // The model still loading is unpinned, then removed.
    for remove in [false, true] {
        let scratch = Scratch::sqlite().await;
        let toml = format!("{}{}", vit("slow", true), vit("other", false));
        let config = config(&folders, &scratch, &toml);
        // Its weights take as long as the test says.
        let held = HeldLoad::new("slow");
        let (engine, _) = self::engine(config.clone(), "node", held.hook()).await;
        tokio::time::timeout(WAIT, async {
            while held.held() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the pinned model starts loading");
        let early = tokio::time::timeout(Duration::from_millis(200), engine.preloads_attempted());
        assert!(early.await.is_err(), "done while a pinned model loads");

        // Then nothing pinned is loading, though the old load goes on.
        let mut next = config.clone();
        if remove {
            next.models.remove("slow");
        } else {
            next.models.get_mut("slow").unwrap().keep_in_memory = false;
        }
        engine.reload(next).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), engine.preloads_attempted())
            .await
            .unwrap_or_else(|_| panic!("still waiting after the reload (removed: {remove})"));
        held.release();
        engine.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sampler_reads_memory_only_under_a_cap() {
    let folders = folders();
    for (max_memory, read) in [("0", false), ("4gb", true)] {
        let scratch = Scratch::sqlite().await;
        let mut config = config(&folders, &scratch, CLASSIFY);
        config.app.max_memory = max_memory.into();
        let (engine, lifecycle) = engine(config, "node", |_| {}).await;
        // The first sample, taken at the build, reads no memory; the next
        // ones read it under a cap.
        let first = lifecycle.load();
        assert_eq!(first.memory, None, "max_memory = {max_memory}");
        let load = sample_until(&lifecycle, |load| load.sampled_at > first.sampled_at).await;
        assert_eq!(load.memory.is_some(), read, "max_memory = {max_memory}");
        engine.shutdown().await;
    }
}
