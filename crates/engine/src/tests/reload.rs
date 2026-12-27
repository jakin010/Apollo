//! A reload on the engine handle: which workers it keeps, rebuilds, adds
//! and removes, the snapshot a running task keeps, the restart-only keys,
//! the judges, and the files a model reads when its config is applied.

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

use tracing::Level;

use crate::Submitted;
use crate::blocklist::Blocklists;
use crate::error::{EngineError, Overload};
use crate::judge::JudgeState;
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, JUDGED, PROFILES_POLICY, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::{HeldLoad, Logs, judging, ppm, secret, wait_within};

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
    engine.recover().await.unwrap();
    // Four run and one waits.
    let mut tasks = Vec::new();
    for _ in 0..5 {
        tasks.push(bulk().await.unwrap().id);
    }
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

/// Added to [`JUDGED`]: a second judge with the same policy.
const OTHER_JUDGE: &str = "[judges.other]\npolicy = \"other.toml\"\n";

/// The serving engine over `config`, with a subject secret.
async fn judging_engine(config: Config) -> Engine {
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    judging(config, store, secret("1"))
}

/// `config`, the policy of its judge `profiles` being `policy`.
fn under_policy(mut config: Config, policy: &str) -> Config {
    let judge = config.judges.get_mut("profiles").unwrap();
    judge.set_policy_text(policy);
    config
}

/// The revision of `judge`'s policy; `None` when there is no such judge.
fn revision(engine: &Engine, judge: &str) -> Option<String> {
    let judge = engine.live().judges.get(&judge.parse().unwrap())?;
    Some(judge.policy().unwrap().revision())
}

async fn is_ready(engine: &Engine, judge: &str) -> bool {
    let name = judge.parse().unwrap();
    let watch = engine.secret_watch().unwrap();
    let ready = || {
        let judge = engine.live().judges.get(&name);
        judge.is_some_and(|j| j.state(Some(watch), &Blocklists::default()) == JudgeState::Ready)
    };
    wait_within(WAIT, ready).await
}

/// The message of the reload to `config`, which must be refused and change
/// nothing.
async fn refusal(engine: &Engine, config: Config) -> String {
    let before = engine.live();
    let message = match engine.reload(config).await {
        Err(EngineError::Config(message)) => message,
        other => panic!("not refused as a config error: {other:?}"),
    };
    assert!(Arc::ptr_eq(&before, &engine.live()), "{message}");
    message
}

#[tokio::test]
async fn a_changed_policy_and_changed_limits_of_a_judge_apply_at_once() {
    let folders = tiny();
    let running = tiny_config(&folders, JUDGED);
    let engine = judging_engine(running.clone()).await;
    let first = revision(&engine, "profiles").unwrap();

    let policy = PROFILES_POLICY.replace("severity = 50", "severity = 55");
    let changed = under_policy(running, &policy);
    let report = engine.reload(changed.clone()).await.unwrap();
    assert_eq!(report.restart_required, Vec::<String>::new());
    let second = revision(&engine, "profiles").unwrap();
    assert_ne!(first, second);

    let mut limits = changed;
    let judge = limits.judges.get_mut("profiles").unwrap();
    judge.max_queued = 3;
    judge.default_deadline_seconds = 7;
    judge.max_deadline_seconds = 11;
    let report = engine.reload(limits).await.unwrap();
    assert_eq!(report.restart_required, Vec::<String>::new());
    let judge = engine.live().judges.get(&"profiles".parse().unwrap());
    let judge = judge.unwrap();
    assert_eq!(judge.max_queued, 3);
    assert_eq!(judge.default_deadline, Duration::from_secs(7));
    assert_eq!(judge.max_deadline, Duration::from_secs(11));
    assert_eq!(revision(&engine, "profiles"), Some(second));
}

#[tokio::test]
async fn a_reload_with_a_wrong_policy_is_refused_and_changes_nothing() {
    let folders = tiny();
    let engine = judging_engine(tiny_config(&folders, JUDGED)).await;
    let wrong = PROFILES_POLICY.replace("label = \"nsfw\"", "label = \"nude\"");
    let expected = "profiles.toml: sets[0].labels[0].evidence[0].label: model `vit` has no \
                    label `nude`";

    let submitted = under_policy(tiny_config(&folders, JUDGED), &wrong);
    let message = refusal(&engine, submitted).await;
    assert!(message.contains(expected), "{message}");

    // Also of a judge that would only be added at the restart.
    let mut added = tiny_config(&folders, &format!("{JUDGED}{OTHER_JUDGE}"));
    added
        .judges
        .get_mut("other")
        .unwrap()
        .set_policy_text(wrong);
    let message = refusal(&engine, added).await;
    let expected = expected.replace("profiles.toml", "other.toml");
    assert!(message.contains(&expected), "{message}");
}

#[tokio::test]
async fn added_and_removed_judges_wait_for_the_restart_and_are_reported_each_time() {
    let folders = tiny();
    let engine = judging_engine(tiny_config(&folders, JUDGED)).await;
    let first = revision(&engine, "profiles");
    let renamed = JUDGED.replace("[judges.profiles]", "[judges.another]");
    for _ in 0..2 {
        let submitted = tiny_config(&folders, &renamed);
        let report = engine.reload(submitted).await.unwrap();
        let names = ["judges.another", "judges.profiles"];
        assert_eq!(report.restart_required, names);
        assert_eq!(engine.status().restart_required, names);
        assert_eq!(revision(&engine, "another"), None);
        assert_eq!(revision(&engine, "profiles"), first);
        assert!(is_ready(&engine, "profiles").await);
    }
}

#[tokio::test]
async fn a_removed_judge_whose_model_the_config_drops_refuses_the_reload() {
    let folders = tiny();
    let engine = judging_engine(tiny_config(&folders, JUDGED)).await;
    // `CLASSIFY` has no `bert`.
    let dropped = tiny_config(&folders, CLASSIFY);
    let mut disabled = tiny_config(&folders, JUDGED);
    disabled.judges.clear();
    disabled.models.get_mut("bert").unwrap().enabled = false;
    for (submitted, problem) in [
        (dropped, "model `bert` is not configured"),
        (disabled, "model `bert` is disabled"),
    ] {
        submitted.validate().unwrap();
        let message = refusal(&engine, submitted).await;
        assert!(message.starts_with("judge `profiles`: "), "{message}");
        assert!(message.contains(problem), "{message}");
    }
}

#[tokio::test]
async fn the_last_judge_is_kept_with_the_name_of_the_secret_file() {
    let folders = tiny();
    let file = folders.dir().join("secret");
    std::fs::write(&file, "1".repeat(32)).unwrap();
    let mut running = tiny_config(&folders, JUDGED);
    running.privacy.subject_key_secret_file = Some(file.to_string_lossy().into_owned());
    let engine = judging_engine(running.clone()).await;

    let mut none = tiny_config(&folders, JUDGED);
    none.judges.clear();
    let report = engine.reload(none).await.unwrap();
    assert_eq!(
        report.restart_required,
        ["privacy.subject_key_secret_file", "judges.profiles"]
    );
    assert_eq!(*engine.config(), running);
    assert!(is_ready(&engine, "profiles").await);
}

#[tokio::test]
async fn cached_results_that_outlive_tasks_are_warned_of_at_start_and_at_each_reload() {
    let (logs, _guard) = Logs::capture(Level::WARN);
    let warnings = || logs.lines("cached results of a judged subject").len();
    let folders = tiny();
    let cached = tiny_config(&folders, &format!("[cache]\n{JUDGED}"));
    let engine = judging_engine(cached.clone()).await;
    assert_eq!(warnings(), 1);
    engine.reload(cached.clone()).await.unwrap();
    assert_eq!(warnings(), 2);

    // The judge it removes still runs.
    let mut removed = cached;
    removed.judges.clear();
    engine.reload(removed).await.unwrap();
    assert_eq!(warnings(), 3);

    engine.reload(tiny_config(&folders, JUDGED)).await.unwrap();
    assert_eq!(warnings(), 3);
}
