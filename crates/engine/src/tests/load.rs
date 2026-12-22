//! The handle's load samples: the pinned models' first loads, resumed tasks
//! past the limit, a reload, and memory read only under a cap.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{MediaKind, TaskState};

use crate::dto::{Database, ModelLoad, Preload};
use crate::lifecycle::{Engine, Lifecycle};
use crate::load_signal::LoadSnapshot;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::HeldLoad;
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;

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

/// Classify of a tiny image under the plan `classify`; the task's id.
async fn classify(engine: &Engine) -> String {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    engine.classify(submission, None).await.unwrap().id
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
            &format!("[app]\nmax_pending = {max_pending}\n{model}"),
        )
    };

    // Three tasks stored under a limit of 4, handed back as their node stops.
    let first = HeldLoad::new("vit");
    let (before, _) = engine(limits(4), "node", first.hook()).await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(classify(&before).await);
    }
    before.hand_back().await;
    first.release();
    drop(before);

    // The node restarts under a limit of 2 and resumes all three.
    let held = HeldLoad::new("vit");
    let (engine, lifecycle) = engine(limits(2), "node", held.hook()).await;
    // The first sample is there at once: idle, on SQLite.
    let load = lifecycle.load();
    assert_eq!(
        (load.utilization, load.free(), &load.database),
        (0.0, Some(2), &Database::NotShared)
    );
    assert_eq!(load.weight(true), 100);
    assert_eq!(engine.recover().await.unwrap(), 3);

    // The resumed tasks take their places whatever the limit: 3 of 2.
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
