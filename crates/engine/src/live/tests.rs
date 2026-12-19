//! The catalog and compiled plans a snapshot holds, as config and the
//! background label download fill them.

use apollo_domain::Label;
use apollo_domain::model::{ModelLabels as CatalogLabels, ModelName};

use std::sync::Arc;

use apollo_inference::DeviceOrigin;
use apollo_inference::testing::{FakeHub, REPO};

use apollo_domain::model::DeviceSpec;

use super::{LabelSource, LabelState, Live, WorkerEnv};
use crate::testing::{Fixture, WAIT, config_in, pdq_config, wait_within};
use crate::workers::ResolvedDevice;
use crate::{Engine, EngineError, Lifecycle};

/// `nsfw` takes its labels from its repo; `category` has them in the config.
/// Plan `gated` stops on nsfw's label 5, plan `open` on its label 1.
const PLANS: &str = r#"
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
    [models.category]
    architecture = "siglip"
    repo = "test/siglip"
    labels = ["food", "sports"]

    [[plans.gated.stages]]
    steps = [{ model = "nsfw", stop_if = { labels = [5], threshold = 0.9 } }]
    [[plans.open.stages]]
    steps = [{ model = "nsfw", stop_if = { labels = [1], threshold = 0.9 } }]
    [[plans.tagged.stages]]
    steps = [{ model = "category", stop_if = { labels = [1], threshold = 0.9 } }]
"#;

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

fn labels(names: &[&str]) -> Vec<Label> {
    Label::indexed(&names.iter().map(ToString::to_string).collect::<Vec<_>>())
}

/// `model`'s labels in the catalog of the running snapshot.
fn catalog_labels(engine: &Engine, name: &str) -> CatalogLabels {
    let models = engine.live().catalog.models();
    models.get(&model(name)).unwrap().labels.clone()
}

/// Sets the labels of `repo` at `main` as the background download does:
/// under the reload lock, in the running snapshot.
async fn download_sets(engine: &Engine, repo: &str, state: LabelState) {
    let _serialized = engine.inner.reloading.lock().await;
    engine.live().labels.set_repo_state(repo, "main", &state);
}

fn fetching(engine: &Engine) -> usize {
    engine.inner.label_fetches.lock().unwrap().len()
}

/// A folder holding a `config.json` with `id2label`, by its path as TOML
/// writes it.
fn folder(dir: &tempfile::TempDir, id2label: &str) -> String {
    std::fs::write(
        dir.path().join("config.json"),
        format!(r#"{{"model_type": "vit", "id2label": {id2label}}}"#),
    )
    .unwrap();
    dir.path().to_str().unwrap().replace('\\', "/")
}

#[tokio::test]
async fn the_snapshot_holds_the_catalog_and_every_compiled_plan_enabled() {
    let f = Fixture::with_config(PLANS).await;
    let live = f.engine.live();
    for plan in ["gated", "open", "tagged"] {
        assert!(live.catalog.plan(plan).unwrap().is_ok(), "{plan}");
    }
    assert!(live.catalog.disabled().is_empty());
    assert_eq!(
        catalog_labels(&f.engine, "nsfw"),
        CatalogLabels::LabelsPending
    );
    assert_eq!(
        catalog_labels(&f.engine, "category"),
        CatalogLabels::Known(labels(&["food", "sports"]))
    );
}

#[tokio::test]
async fn repo_labels_set_by_the_download_are_known_and_disable_the_plan_whose_stop_if_they_fail() {
    let f = Fixture::with_config(PLANS).await;
    download_sets(
        &f.engine,
        "test/nsfw",
        LabelState::Known(labels(&["normal", "nsfw"])),
    )
    .await;

    let live = f.engine.live();
    assert_eq!(
        catalog_labels(&f.engine, "nsfw"),
        CatalogLabels::Known(labels(&["normal", "nsfw"]))
    );
    let reason = live.catalog.plan("gated").unwrap().unwrap_err();
    assert_eq!(
        reason.to_string(),
        "plan `gated`: step `nsfw`: stop_if label id 5 is not one of the labels of model `nsfw`"
    );
    assert!(live.catalog.plan("open").unwrap().is_ok());
    assert!(live.catalog.plan("tagged").unwrap().is_ok());
    assert_eq!(
        live.catalog.disabled().into_keys().collect::<Vec<_>>(),
        ["gated"]
    );
}

#[tokio::test]
async fn a_failed_download_leaves_the_labels_pending_and_every_plan_enabled() {
    let f = Fixture::with_config(PLANS).await;
    download_sets(
        &f.engine,
        "test/nsfw",
        LabelState::NotKnown {
            reason: "HTTP 503".into(),
        },
    )
    .await;
    assert_eq!(
        catalog_labels(&f.engine, "nsfw"),
        CatalogLabels::LabelsPending
    );
    assert!(f.engine.live().catalog.disabled().is_empty());
}

#[tokio::test]
async fn a_plan_that_does_not_compile_refuses_the_reload_and_the_running_plans_stay() {
    let f = Fixture::with_config(PLANS).await;
    let mut bad = config_in(&f.dir, PLANS);
    bad.plans.insert(
        "broken".into(),
        "[[plans.broken.stages]]\nsteps = [{ model = \"absent\" }]"
            .parse::<apollo_config::Config>()
            .unwrap()
            .plans
            .remove("broken")
            .unwrap(),
    );
    let err = f.engine.reload(bad, None).await.unwrap_err();
    assert!(matches!(err, EngineError::Config(_)), "{err}");
    assert!(err.to_string().contains("plan `broken`"), "{err}");

    let live = f.engine.live();
    assert_eq!(live.generation, 1);
    assert!(live.catalog.plan("broken").is_none());
    assert!(live.catalog.plan("gated").unwrap().is_ok());
}

#[tokio::test]
async fn a_reload_swaps_in_the_new_plans_with_the_rest() {
    let f = Fixture::with_config(PLANS).await;
    let changed = PLANS.replace("plans.open.", "plans.renamed.");
    f.engine
        .reload(config_in(&f.dir, &changed), None)
        .await
        .unwrap();
    let live = f.engine.live();
    assert_eq!(live.generation, 2);
    assert!(live.catalog.plan("open").is_none());
    assert!(live.catalog.plan("renamed").unwrap().is_ok());
    assert!(live.config.plans.contains_key("renamed"));
}

#[tokio::test]
async fn repo_labels_kept_by_a_reload_check_the_new_snapshot_s_plans_at_once() {
    let f = Fixture::with_config(PLANS).await;
    download_sets(
        &f.engine,
        "test/nsfw",
        LabelState::Known(labels(&["normal", "nsfw"])),
    )
    .await;
    f.engine
        .reload(config_in(&f.dir, PLANS), None)
        .await
        .unwrap();

    let live = f.engine.live();
    assert_eq!(live.generation, 2);
    assert_eq!(
        catalog_labels(&f.engine, "nsfw"),
        CatalogLabels::Known(labels(&["normal", "nsfw"]))
    );
    assert_eq!(
        live.catalog.disabled().into_keys().collect::<Vec<_>>(),
        ["gated"]
    );
}

#[tokio::test]
async fn a_path_model_s_folder_labels_are_known_at_apply_and_no_download_is_wanted() {
    let models = tempfile::tempdir().unwrap();
    let path = folder(&models, r#"{"0": "normal", "1": "nsfw"}"#);
    let toml = format!(
        r#"
        [models.local]
        architecture = "vit"
        path = "{path}"
        [[plans.p.stages]]
        steps = [{{ model = "local", stop_if = {{ labels = [1], threshold = 0.9 }} }}]
        "#
    );
    let f = Fixture::with_config(&toml).await;
    let live = f.engine.live();
    let config = &live.config.models["local"];

    assert_eq!(LabelSource::of(config), LabelSource::Folder);
    assert_eq!(
        live.labels.get("local"),
        Some(LabelState::Known(labels(&["normal", "nsfw"])))
    );
    assert_eq!(
        catalog_labels(&f.engine, "local"),
        CatalogLabels::Known(labels(&["normal", "nsfw"]))
    );
    assert!(
        live.labels
            .waiting(&config.repo, config.revision())
            .is_empty()
    );
    assert_eq!(fetching(&f.engine), 0);
    assert!(live.catalog.plan("p").unwrap().is_ok());
}

#[tokio::test]
async fn inline_id2label_and_labels_file_win_over_the_folder() {
    let models = tempfile::tempdir().unwrap();
    let path = folder(&models, r#"{"0": "folder"}"#);
    let labels_file = models.path().join("labels.json");
    std::fs::write(&labels_file, r#"{"0": "from_file", "1": "second"}"#).unwrap();
    let labels_file = labels_file.to_str().unwrap().replace('\\', "/");
    let toml = format!(
        r#"
        [models.inline]
        architecture = "vit"
        path = "{path}"
        id2label = {{ 0 = "inline" }}
        [models.file]
        architecture = "vit"
        path = "{path}"
        labels_file = "{labels_file}"
        "#
    );
    let f = Fixture::with_config(&toml).await;
    let live = f.engine.live();

    for name in ["inline", "file"] {
        assert_eq!(
            LabelSource::of(&live.config.models[name]),
            LabelSource::Config,
            "{name}"
        );
    }
    assert_eq!(
        catalog_labels(&f.engine, "inline"),
        CatalogLabels::Known(labels(&["inline"]))
    );
    assert_eq!(
        catalog_labels(&f.engine, "file"),
        CatalogLabels::Known(labels(&["from_file", "second"]))
    );
    assert_eq!(fetching(&f.engine), 0);
}

#[tokio::test]
async fn labels_the_background_download_brings_disable_a_plan_whose_stop_if_they_fail() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeHub::new(&[], &[]);
    fake.serve(
        "config.json",
        br#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 8}"#,
    );
    let toml = PLANS.replace("test/nsfw", REPO);
    let mut config = config_in(&dir, &toml);
    config.app.cache_dir = Some(fake.cache_dir().to_string_lossy().into_owned());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = Engine::build(
        Arc::new(config),
        storage,
        None,
        "node".into(),
        lifecycle,
        None,
        Some(fake.endpoint().to_string()),
    )
    .unwrap();

    assert!(wait_within(WAIT, || !engine.live().catalog.disabled().is_empty()).await);
    assert_eq!(
        catalog_labels(&engine, "nsfw"),
        CatalogLabels::Known(labels(&["normal", "nsfw"]))
    );
    assert_eq!(
        engine
            .live()
            .catalog
            .disabled()
            .into_keys()
            .collect::<Vec<_>>(),
        ["gated"]
    );
    assert!(engine.live().catalog.plan("open").unwrap().is_ok());
}

#[tokio::test]
async fn the_snapshot_holds_a_new_worker_beside_each_legacy_one() {
    let toml = format!(
        "{PLANS}\n[models.off]\narchitecture = \"vit\"\nrepo = \"test/off\"\nenabled = false\n"
    );
    let f = Fixture::with_config(&toml).await;
    let live = f.engine.live();
    for name in ["nsfw", "category"] {
        assert!(live.registry.get(name).is_some(), "{name}");
        assert!(live.workers.get(name).is_some(), "{name}");
        let device = live.workers.device(name).unwrap();
        assert_eq!(device.spec, live.config.app.device, "{name}");
        assert_eq!(device.origin, Some(DeviceOrigin::App), "{name}");
        assert!(live.workers.sr1(name).is_some() && live.workers.mr1(name).is_some());
    }
    assert!(live.registry.get("off").is_none() && live.workers.get("off").is_none());
}

#[tokio::test]
async fn a_reload_keeps_the_new_workers_whose_load_key_is_unchanged() {
    let f = Fixture::with_config(PLANS).await;
    let before = f.engine.live().workers.get("nsfw").unwrap();
    let changed = PLANS.replace("plans.open.", "plans.renamed.");
    f.engine
        .reload(config_in(&f.dir, &changed), None)
        .await
        .unwrap();
    let after = f.engine.live().workers.get("nsfw").unwrap();
    assert!(Arc::ptr_eq(&before, &after));
}

/// [`PLANS`] with `nsfw` on its own `device`.
fn nsfw_on(device: &str) -> String {
    PLANS.replace(
        "repo = \"test/nsfw\"",
        &format!("repo = \"test/nsfw\"\n    device = \"{device}\""),
    )
}

#[tokio::test]
async fn a_reload_that_moves_one_model_rebuilds_only_its_workers_in_one_snapshot() {
    let f = Fixture::with_config(PLANS).await;
    let before = f.engine.live();
    let report = f
        .engine
        .reload(config_in(&f.dir, &nsfw_on("cpu")), None)
        .await
        .unwrap();
    assert_eq!(report.models.reloaded, ["nsfw"]);
    assert_eq!(report.models.kept, ["category"]);

    let live = f.engine.live();
    assert_eq!(live.generation, 2);
    assert_eq!(
        live.workers.device("nsfw"),
        Some(ResolvedDevice {
            spec: DeviceSpec::Cpu,
            origin: Some(DeviceOrigin::Model),
        })
    );
    let nsfw = |live: &Live| {
        (
            live.registry.get("nsfw").unwrap(),
            live.workers.get("nsfw").unwrap(),
        )
    };
    let category = |live: &Live| {
        (
            live.registry.get("category").unwrap(),
            live.workers.get("category").unwrap(),
        )
    };
    let (legacy, new) = nsfw(&live);
    assert!(!Arc::ptr_eq(&legacy, &nsfw(&before).0));
    assert!(!Arc::ptr_eq(&new, &nsfw(&before).1));
    let (legacy, new) = category(&live);
    assert!(Arc::ptr_eq(&legacy, &category(&before).0));
    assert!(Arc::ptr_eq(&new, &category(&before).1));
}

#[tokio::test]
async fn a_reload_whose_model_device_does_not_open_is_refused_and_the_running_config_stays() {
    let f = Fixture::with_config(PLANS).await;
    let before = f.engine.live();
    for device in ["metal:99", "cuda:99"] {
        let err = f
            .engine
            .reload(config_in(&f.dir, &nsfw_on(device)), None)
            .await
            .unwrap_err();
        let EngineError::Config(message) = &err else {
            panic!("not a config error: {err:?}");
        };
        assert!(message.contains("model `nsfw`"), "{message}");
        assert!(message.contains(&format!("device `{device}`")), "{message}");
        assert!(message.contains("from `[models.nsfw].device`"), "{message}");

        let live = f.engine.live();
        assert!(Arc::ptr_eq(&live, &before), "{device}");
        assert_eq!(live.config.models["nsfw"].device, None);
    }
}

#[tokio::test]
async fn a_snapshot_with_a_device_the_table_refuses_is_refused_and_the_running_one_stays() {
    let lists = tempfile::tempdir().unwrap();
    let toml = format!("{PLANS}\n{}", pdq_config(lists.path(), 1));
    let f = Fixture::with_config(&toml).await;
    let before = f.engine.live();
    let mut refused = config_in(&f.dir, &toml);
    // Config validation refuses any device on pdq before a reload gets here;
    // the device table refuses it too.
    refused.models.get_mut("hash").unwrap().device = Some("metal".into());
    let inner = &f.engine.inner;
    let env = WorkerEnv {
        device: inner.device,
        device_kind: inner.device_kind,
        cache_dir: inner.cache_dir.as_ref(),
        idle_ms: &inner.idle_ms,
        metrics: &inner.metrics,
        preloaded: &inner.preloaded,
        load_hook: inner.load_hook.as_ref(),
    };
    let err = match Live::build(Arc::new(refused), &env, Some(&before), None, 2) {
        Ok(_) => panic!("a pdq model on Metal was built"),
        Err(err) => err,
    };
    let EngineError::Config(message) = &err else {
        panic!("not a config error: {err:?}");
    };
    assert!(message.contains("model `hash`"), "{message}");
    assert!(message.contains("device `metal`"), "{message}");
    assert!(message.contains("from `[models.hash].device`"), "{message}");
    assert!(
        message.contains("is not allowed for pdq models"),
        "{message}"
    );
    assert!(Arc::ptr_eq(&f.engine.live(), &before));
}

#[tokio::test]
async fn a_reload_keeps_the_cpu_threads_and_the_request_size_and_reports_them() {
    let f = Fixture::with_config(PLANS).await;
    let mut changed = config_in(&f.dir, &PLANS.replace("plans.open.", "plans.renamed."));
    changed.inference.cpu_threads = Some(3);
    changed.limits.max_request_bytes = "1mb".into();
    let report = f.engine.reload(changed, None).await.unwrap();
    let kept = ["inference.cpu_threads", "limits.max_request_bytes"];
    assert_eq!(report.restart_required, kept);

    let live = f.engine.live();
    assert_eq!(live.restart_required, kept);
    let running = config_in(&f.dir, PLANS);
    assert_eq!(
        live.config.inference.cpu_threads,
        running.inference.cpu_threads
    );
    assert_eq!(
        live.config.limits.max_request_bytes,
        running.limits.max_request_bytes
    );
    // The rest applies at once.
    assert!(live.catalog.plan("renamed").unwrap().is_ok());
}
