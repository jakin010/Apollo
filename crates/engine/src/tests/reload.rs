//! A reload on the engine handle: which workers it keeps, rebuilds, adds
//! and removes, the snapshot a running task keeps, the restart-only keys,
//! and the files a model reads when its config is applied.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::MediaKind;
use apollo_domain::TaskState;
use apollo_domain::model::ModelLabels;
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::Slot;
use apollo_domain::task::{RunProfile, WorkClass};

use crate::Submitted;
use crate::error::{EngineError, Overload};
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::config_in;
use crate::testing::fixture::Fixture;
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::{HeldLoad, ppm, wait_within};

const WAIT: Duration = Duration::from_secs(60);

/// The tiny vit three times: `vit` (plan `classify`), `other` (plan
/// `other`) and `extra`, disabled.
const MODELS: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.other]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "food", 1 = "sports" }
    [models.extra]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    enabled = false

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
    [[plans.other.stages]]
    steps = [{ model = "other" }]
"#;

/// [`MODELS`] without `other` and its plan.
const WITHOUT_OTHER: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.extra]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    enabled = false

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
"#;

/// The tiny models' folders, holding the database too.
fn tiny() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

fn tiny_config(folders: &TinyFolders, toml: &str) -> Config {
    config_in(folders.dir(), folders.models(), toml)
}

/// Classify of a tiny image under the plan `plan`.
async fn classify(engine: &Engine, plan: &str) -> Result<Submitted, EngineError> {
    classify_as(engine, plan, WorkClass::Interactive).await
}

/// [`classify`] as work of `class`.
async fn classify_as(
    engine: &Engine, plan: &str, class: WorkClass,
) -> Result<Submitted, EngineError> {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named(plan.into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    engine.classify(submission, None).await
}

/// `model`'s label names in the catalog.
fn labels(engine: &Engine, model: &str) -> Vec<String> {
    let catalog = engine.catalog();
    let entry = catalog.iter().find(|entry| entry.name == model).unwrap();
    let ModelLabels::Known(labels) = &entry.labels else {
        panic!("the labels of `{model}` are pending");
    };
    labels.iter().map(|label| label.name.clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_keeps_unchanged_models_and_replaces_changed_ones() {
    let folders = tiny();
    let engine = Fixture::engine(tiny_config(&folders, MODELS), None)
        .await
        .unwrap();
    let before = engine.live();
    let worker = |engine: &Engine, model: &str| engine.live().workers.get(model).unwrap();

    // vit: only its timeout and admission limit change (read per use): kept.
    // other: its labels change (baked into the loaded model): rebuilt.
    // extra: enabled now: added.
    let changed = MODELS
        .replace(
            "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n    [models.other]",
            "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n    timeout = 99\n    max_pending = 3\n    [models.other]",
        )
        .replace("1 = \"sports\"", "1 = \"art\"")
        .replace("enabled = false", "enabled = true");
    let report = engine
        .reload(tiny_config(&folders, &changed))
        .await
        .unwrap();
    assert_eq!(report.generation, 2);
    assert_eq!(report.models.kept, ["vit"]);
    assert_eq!(report.models.reloaded, ["other"]);
    assert_eq!(report.models.added, ["extra"]);
    assert!(report.models.removed.is_empty());
    assert!(report.restart_required.is_empty());

    assert!(Arc::ptr_eq(
        &before.workers.get("vit").unwrap(),
        &worker(&engine, "vit")
    ));
    assert!(!Arc::ptr_eq(
        &before.workers.get("other").unwrap(),
        &worker(&engine, "other")
    ));
    let config = engine.config();
    assert_eq!(config.models["vit"].timeout, 99);
    assert_eq!(config.models["vit"].max_pending, 3);
    assert_eq!(engine.config_generation().0, 2);
    // The new labels are listed at once.
    assert_eq!(labels(&engine, "other"), ["food", "art"]);

    // Removing a model, and the plan that used it.
    let report = engine
        .reload(tiny_config(
            &folders,
            &WITHOUT_OTHER.replace("enabled = false", ""),
        ))
        .await
        .unwrap();
    assert_eq!(report.models.removed, ["other"]);
    assert_eq!(report.models.kept, ["extra", "vit"]);
    assert!(engine.live().workers.get("other").is_none());
    let refused = classify(&engine, "other").await;
    assert!(
        matches!(refused, Err(EngineError::UnknownPlan(ref plan)) if plan == "other"),
        "{refused:?}"
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_keeps_the_config_it_started_with() {
    let folders = tiny();
    let config = tiny_config(&folders, MODELS);
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let held = HeldLoad::new("other");
    let engine = engine_with_load_hook(
        Arc::new(config),
        store,
        None,
        "node".into(),
        lifecycle,
        held.hook(),
    );

    // Its run has read the snapshot and waits for `other`'s load.
    let id = classify(&engine, "other").await.unwrap().id;
    assert!(wait_within(WAIT, || held.held() == 1).await);
    engine
        .reload(tiny_config(&folders, WITHOUT_OTHER))
        .await
        .unwrap();
    assert!(engine.live().workers.get("other").is_none());
    assert!(matches!(
        classify(&engine, "other").await,
        Err(EngineError::UnknownPlan(_))
    ));

    held.release();
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let inspect = engine.inspect();
    let results = inspect.results(&id).await;
    let Slot::Unit { step, .. } = &results[0].0;
    assert_eq!(step.as_str(), "other");
    inspect.idle().await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_changes_the_bulk_limit_at_once_and_keeps_the_bulk_cap() {
    let folders = tiny();
    let config = |app: &str| tiny_config(&folders, &format!("[app]\n{app}\n{MODELS}"));
    let running = config("max_concurrent_bulk = 4\nmax_pending_bulk = 1");
    let store = apollo_storage::store::open(&running.database)
        .await
        .unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let held = HeldLoad::new("other");
    let engine = engine_with_load_hook(
        Arc::new(running),
        store,
        None,
        "node".into(),
        lifecycle,
        held.hook(),
    );
    // Held at `other`'s load, the accepted tasks stay in flight.
    let bulk = async || classify_as(&engine, "other", WorkClass::Bulk).await;
    let assert_refused = |result: Result<Submitted, EngineError>, limit: usize| match result {
        Err(EngineError::Overloaded { reason, message }) => {
            assert_eq!(reason, Overload::Bulk);
            assert!(message.contains(&format!("limit {limit}")), "{message}");
        }
        other => panic!("not refused at limit {limit}: {other:?}"),
    };
    let mut tasks = vec![bulk().await.unwrap().id];
    assert_refused(bulk().await, 1);

    let report = engine
        .reload(config("max_concurrent_bulk = 5\nmax_pending_bulk = 2"))
        .await
        .unwrap();
    assert_eq!(report.restart_required, ["app.max_concurrent_bulk"]);
    let app = &engine.config().app;
    assert_eq!((app.max_concurrent_bulk(), app.max_pending_bulk), (4, 2));
    tasks.push(bulk().await.unwrap().id);
    assert_refused(bulk().await, 2);

    held.release();
    for id in &tasks {
        let task = engine.wait_for(id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
    }
    engine.inspect().idle().await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_only_changes_are_reported_and_invalid_configs_rejected() {
    let folders = tiny();
    let engine = Fixture::engine(tiny_config(&folders, MODELS), None)
        .await
        .unwrap();
    let mut changed = tiny_config(&folders, MODELS);
    changed.app.port += 1;
    changed.app.max_retries += 5;
    let report = engine.reload(changed).await.unwrap();
    assert_eq!(report.restart_required, ["app.port"]);
    let defaults = "".parse::<Config>().unwrap().app;
    let running = engine.config();
    assert_eq!(running.app.port, defaults.port);
    assert_eq!(running.app.max_retries, defaults.max_retries + 5);

    // A plan on an unknown model changes nothing.
    let mut unknown = tiny_config(&folders, MODELS);
    unknown.models.remove("other");
    let refused = engine.reload(unknown).await;
    assert!(
        matches!(refused, Err(EngineError::Config(_))),
        "{refused:?}"
    );
    assert_eq!(engine.config_generation().0, 2);
    // Nor does one without models.
    let refused = engine.reload("".parse::<Config>().unwrap()).await;
    assert!(
        matches!(refused, Err(EngineError::Config(_))),
        "{refused:?}"
    );
    assert_eq!(engine.config_generation().0, 2);
    assert!(engine.live().workers.get("other").is_some());
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_loads_the_files_read_when_the_config_was_applied() {
    let folders = tiny();
    let list = folders.dir().join("blocklist.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let toml = format!(
        "[models.blocklist]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\" }}\n\
         [[plans.hash.stages]]\nsteps = [{{ model = \"blocklist\" }}]\n",
        list.display()
    );
    let engine = Fixture::engine(tiny_config(&folders, &toml), None)
        .await
        .unwrap();

    // The file changes on disk, without a reload: the model still loads the
    // list that was validated.
    std::fs::write(&list, "not a hash list\n").unwrap();
    engine.load_model("blocklist").await.unwrap();

    // A reload reads the file again, and refuses it.
    let mut again = toml.parse::<Config>().unwrap();
    again.database = engine.config().database.clone();
    again.app.cache_dir = engine.config().app.cache_dir.clone();
    let refused = engine.reload(again).await.unwrap_err();
    assert!(
        refused.to_string().contains("blocklist.txt`: line 1"),
        "{refused}"
    );
    assert_eq!(engine.config_generation().0, 1);
    engine.shutdown().await;
}
