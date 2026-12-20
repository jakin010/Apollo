//! The catalog, compiled plans, workers and labels a snapshot holds, as the
//! config, an earlier snapshot and the background label download fill them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use apollo_config::Config;
use apollo_domain::Label;
use apollo_domain::cancel::CancelToken;
use apollo_domain::model::DeviceSpec;
use apollo_domain::model::{ModelLabels as CatalogLabels, ModelName};
use apollo_inference::testing::{tiny_vit_config, tiny_vit_weights};
use apollo_inference::{DeviceOrigin, FileHashCache, ModelConfigExt, ModelFiles};

use super::{LabelSource, LabelState, Live};
use crate::EngineError;
use crate::dto::RegistryChanges;
use crate::metrics::Metrics;
use crate::testing::{config_at, pdq_config};
use crate::workers::{ResolvedDevice, WorkerEnv};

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

/// Snapshots built as the engine builds them, their database and cache
/// directory in one temp folder.
struct Snapshots {
    dir: tempfile::TempDir,
    cache_dir: PathBuf,
    idle_ms: Arc<AtomicU64>,
    metrics: Metrics,
    preloaded: Arc<tokio::sync::Notify>,
}

impl Snapshots {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().to_path_buf();
        Self {
            dir,
            cache_dir,
            idle_ms: Arc::new(AtomicU64::new(0)),
            metrics: Metrics::new(),
            preloaded: Arc::default(),
        }
    }

    /// `toml` with the database and cache directory here.
    fn config(&self, toml: &str) -> Config {
        config_at(&self.dir, toml)
    }

    fn env(&self) -> WorkerEnv<'_> {
        WorkerEnv {
            cache_dir: Some(&self.cache_dir),
            idle_ms: &self.idle_ms,
            metrics: &self.metrics,
            preloaded: &self.preloaded,
            load_hook: None,
        }
    }

    /// The snapshot of `config`, built over `previous` as a reload builds
    /// it, with the generation after `previous`'s.
    fn build(
        &self, config: Config, previous: Option<&Live>,
    ) -> Result<(Live, RegistryChanges), EngineError> {
        let generation = previous.map_or(1, |p| p.generation + 1);
        Live::build(Arc::new(config), &self.env(), previous, generation)
    }

    /// The snapshot of `toml`, as the engine starts with it.
    fn first(&self, toml: &str) -> Live {
        match self.build(self.config(toml), None) {
            Ok((live, _)) => live,
            Err(err) => panic!("building the snapshot: {err}"),
        }
    }
}

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

fn labels(names: &[&str]) -> Vec<Label> {
    Label::indexed(&names.iter().map(ToString::to_string).collect::<Vec<_>>())
}

/// `model`'s labels in the snapshot's catalog.
fn catalog_labels(live: &Live, name: &str) -> CatalogLabels {
    let models = live.catalog.models();
    models.get(&model(name)).unwrap().labels.clone()
}

/// Sets the labels of `repo` at `main` as the background download does.
fn download_sets(live: &Live, repo: &str, state: &LabelState) {
    live.labels.set_repo_state(repo, "main", state);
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
    let snapshots = Snapshots::new();
    let live = snapshots.first(PLANS);
    for plan in ["gated", "open", "tagged"] {
        assert!(live.catalog.plan(plan).unwrap().is_ok(), "{plan}");
    }
    assert!(live.catalog.disabled().is_empty());
    assert_eq!(catalog_labels(&live, "nsfw"), CatalogLabels::LabelsPending);
    assert_eq!(
        catalog_labels(&live, "category"),
        CatalogLabels::Known(labels(&["food", "sports"]))
    );
}

#[tokio::test]
async fn repo_labels_set_by_the_download_are_known_and_disable_the_plan_whose_stop_if_they_fail() {
    let snapshots = Snapshots::new();
    let live = snapshots.first(PLANS);
    download_sets(
        &live,
        "test/nsfw",
        &LabelState::Known(labels(&["normal", "nsfw"])),
    );

    assert_eq!(
        catalog_labels(&live, "nsfw"),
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
    let snapshots = Snapshots::new();
    let live = snapshots.first(PLANS);
    download_sets(
        &live,
        "test/nsfw",
        &LabelState::NotKnown {
            reason: "HTTP 503".into(),
        },
    );
    assert_eq!(catalog_labels(&live, "nsfw"), CatalogLabels::LabelsPending);
    assert!(live.catalog.disabled().is_empty());
}

#[tokio::test]
async fn a_plan_that_does_not_compile_refuses_the_snapshot() {
    let snapshots = Snapshots::new();
    let running = snapshots.first(PLANS);
    let mut bad = snapshots.config(PLANS);
    bad.plans.insert(
        "broken".into(),
        "[[plans.broken.stages]]\nsteps = [{ model = \"absent\" }]"
            .parse::<apollo_config::Config>()
            .unwrap()
            .plans
            .remove("broken")
            .unwrap(),
    );
    let Err(err) = snapshots.build(bad, Some(&running)) else {
        panic!("a plan over an unknown model was built");
    };
    assert!(matches!(err, EngineError::Config(_)), "{err}");
    assert!(err.to_string().contains("plan `broken`"), "{err}");
}

#[tokio::test]
async fn a_snapshot_built_over_another_holds_the_new_plans_with_the_rest() {
    let snapshots = Snapshots::new();
    let running = snapshots.first(PLANS);
    let changed = PLANS.replace("plans.open.", "plans.renamed.");
    let (live, _) = snapshots
        .build(snapshots.config(&changed), Some(&running))
        .unwrap();
    assert_eq!(live.generation, 2);
    assert!(live.catalog.plan("open").is_none());
    assert!(live.catalog.plan("renamed").unwrap().is_ok());
    assert!(live.config.plans.contains_key("renamed"));
}

#[tokio::test]
async fn repo_labels_kept_by_a_new_snapshot_check_its_plans_at_once() {
    let snapshots = Snapshots::new();
    let running = snapshots.first(PLANS);
    download_sets(
        &running,
        "test/nsfw",
        &LabelState::Known(labels(&["normal", "nsfw"])),
    );
    let (live, _) = snapshots
        .build(snapshots.config(PLANS), Some(&running))
        .unwrap();

    assert_eq!(live.generation, 2);
    assert_eq!(
        catalog_labels(&live, "nsfw"),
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
    let snapshots = Snapshots::new();
    let live = snapshots.first(&toml);
    let config = &live.config.models["local"];

    assert_eq!(LabelSource::of(config), LabelSource::Folder);
    assert_eq!(
        live.labels.get("local"),
        Some(LabelState::Known(labels(&["normal", "nsfw"])))
    );
    assert_eq!(
        catalog_labels(&live, "local"),
        CatalogLabels::Known(labels(&["normal", "nsfw"]))
    );
    assert!(
        live.labels
            .waiting(&config.repo, config.revision())
            .is_empty()
    );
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
    let snapshots = Snapshots::new();
    let live = snapshots.first(&toml);

    for name in ["inline", "file"] {
        assert_eq!(
            LabelSource::of(&live.config.models[name]),
            LabelSource::Config,
            "{name}"
        );
    }
    assert_eq!(
        catalog_labels(&live, "inline"),
        CatalogLabels::Known(labels(&["inline"]))
    );
    assert_eq!(
        catalog_labels(&live, "file"),
        CatalogLabels::Known(labels(&["from_file", "second"]))
    );
}

#[tokio::test]
async fn the_snapshot_holds_a_worker_for_each_enabled_model() {
    let toml = format!(
        "{PLANS}\n[models.off]\narchitecture = \"vit\"\nrepo = \"test/off\"\nenabled = false\n"
    );
    let snapshots = Snapshots::new();
    let live = snapshots.first(&toml);
    for name in ["nsfw", "category"] {
        assert!(live.workers.get(name).is_some(), "{name}");
        let device = live.workers.device(name).unwrap();
        assert_eq!(device.spec, live.config.app.device, "{name}");
        assert_eq!(device.origin, Some(DeviceOrigin::App), "{name}");
        assert!(live.workers.sr1(name).is_some() && live.workers.mr1(name).is_some());
    }
    assert!(live.workers.get("off").is_none());
}

#[tokio::test]
async fn a_new_snapshot_keeps_the_workers_whose_load_key_is_unchanged() {
    let snapshots = Snapshots::new();
    let running = snapshots.first(PLANS);
    let changed = PLANS.replace("plans.open.", "plans.renamed.");
    let (live, changes) = snapshots
        .build(snapshots.config(&changed), Some(&running))
        .unwrap();
    assert_eq!(changes.kept, ["category", "nsfw"]);
    let before = running.workers.get("nsfw").unwrap();
    let after = live.workers.get("nsfw").unwrap();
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
async fn a_snapshot_that_moves_one_model_rebuilds_only_its_worker() {
    let snapshots = Snapshots::new();
    let before = snapshots.first(PLANS);
    let (live, changes) = snapshots
        .build(snapshots.config(&nsfw_on("cpu")), Some(&before))
        .unwrap();
    assert_eq!(changes.reloaded, ["nsfw"]);
    assert_eq!(changes.kept, ["category"]);

    assert_eq!(live.generation, 2);
    assert_eq!(
        live.workers.device("nsfw"),
        Some(ResolvedDevice {
            spec: DeviceSpec::Cpu,
            origin: Some(DeviceOrigin::Model),
        })
    );
    let worker = |live: &Live, name: &str| live.workers.get(name).unwrap();
    assert!(!Arc::ptr_eq(
        &worker(&live, "nsfw"),
        &worker(&before, "nsfw")
    ));
    assert!(Arc::ptr_eq(
        &worker(&live, "category"),
        &worker(&before, "category")
    ));
}

#[tokio::test]
async fn a_snapshot_whose_model_device_does_not_open_is_refused() {
    let snapshots = Snapshots::new();
    let before = snapshots.first(PLANS);
    for device in ["metal:99", "cuda:99"] {
        let Err(err) = snapshots.build(snapshots.config(&nsfw_on(device)), Some(&before)) else {
            panic!("a snapshot on `{device}` was built");
        };
        let EngineError::Config(message) = &err else {
            panic!("not a config error: {err:?}");
        };
        assert!(message.contains("model `nsfw`"), "{message}");
        assert!(message.contains(&format!("device `{device}`")), "{message}");
        assert!(message.contains("from `[models.nsfw].device`"), "{message}");
    }
}

#[tokio::test]
async fn a_snapshot_with_a_device_the_table_refuses_is_refused() {
    let lists = tempfile::tempdir().unwrap();
    let toml = format!("{PLANS}\n{}", pdq_config(lists.path(), 1));
    let snapshots = Snapshots::new();
    let before = snapshots.first(&toml);
    let mut refused = snapshots.config(&toml);
    // Config validation refuses any device on pdq before a reload gets here;
    // the device table refuses it too.
    refused.models.get_mut("hash").unwrap().device = Some("metal".into());
    let Err(err) = snapshots.build(refused, Some(&before)) else {
        panic!("a pdq model on Metal was built");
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
}

// A `path` model's files, hashed at apply.

/// A folder holding the tiny vit (two outputs).
fn tiny_vit_folder() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("config.json", tiny_vit_config("")),
        ("model.safetensors", tiny_vit_weights(2)),
        ("preprocessor_config.json", b"{}".to_vec()),
    ] {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    folder
}

/// Model `local`, the tiny vit in `folder`, and plan `p` running it.
fn local_model(folder: &Path) -> String {
    let path = folder.to_str().unwrap().replace('\\', "/");
    format!(
        r#"
        [models.local]
        architecture = "vit"
        path = "{path}"
        id2label = {{ 0 = "normal", 1 = "nsfw" }}
        [[plans.p.stages]]
        steps = [{{ model = "local" }}]
        "#
    )
}

/// What `local`'s new worker's load gives.
async fn load_local(live: &Live) -> Result<(), String> {
    let handle = live.workers.get("local").unwrap();
    handle
        .ensure_loaded(&CancelToken::new())
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn a_path_model_s_files_are_hashed_at_apply_into_its_sr1_mr1_and_the_cache() {
    let folder = tiny_vit_folder();
    let snapshots = Snapshots::new();
    let live = snapshots.first(&local_model(folder.path()));
    let model = &live.config.models["local"];
    let scratch = tempfile::tempdir().unwrap();
    let hashed =
        ModelFiles::read_hashed("local", model, &mut FileHashCache::open(scratch.path())).unwrap();
    assert!(hashed.hashes.is_some());
    let mr1 = live.workers.mr1("local");
    assert!(mr1.is_some());
    assert_eq!(mr1.as_deref(), model.mr1(&hashed, None).as_deref());
    let numerics = live.workers.get("local").unwrap().numerics().clone();
    assert_eq!(
        live.workers.sr1("local").as_deref(),
        model.sr1(&hashed, None, &numerics).as_deref()
    );
    assert!(
        snapshots
            .dir
            .path()
            .join(FileHashCache::FILE_NAME)
            .is_file(),
        "the hash cache was not written to the cache base"
    );
    load_local(&live).await.unwrap();
}

#[tokio::test]
async fn a_file_changed_before_a_load_fails_it_and_a_new_snapshot_hashes_again_with_a_new_mr1() {
    let folder = tiny_vit_folder();
    let toml = local_model(folder.path());
    let snapshots = Snapshots::new();
    let before = snapshots.first(&toml);
    let preprocessor = folder.path().join("preprocessor_config.json");
    std::fs::write(&preprocessor, b"{ }").unwrap();

    let message = load_local(&before).await.unwrap_err();
    assert!(message.contains("model `local`"), "{message}");
    assert!(
        message.contains(&preprocessor.display().to_string()),
        "{message}"
    );
    assert!(message.contains("reload the config"), "{message}");

    let (after, changes) = snapshots
        .build(snapshots.config(&toml), Some(&before))
        .unwrap();
    assert_eq!(changes.reloaded, ["local"]);
    assert!(after.workers.mr1("local").is_some());
    assert_ne!(after.workers.mr1("local"), before.workers.mr1("local"));
    load_local(&after).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_folder_or_file_refuses_the_snapshot_as_a_config_error() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tiny_vit_folder();
    let toml = local_model(folder.path());
    let snapshots = Snapshots::new();
    let before = snapshots.first(&toml);
    let config = Arc::new(snapshots.config(&toml));
    let weights = folder.path().join("model.safetensors");
    for (unreadable, mode) in [(&weights, 0o644), (&folder.path().to_path_buf(), 0o755)] {
        std::fs::set_permissions(unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&weights).is_ok() && std::fs::read_dir(folder.path()).is_ok() {
            // Running as root: permissions don't stop a read.
            std::fs::set_permissions(unreadable, std::fs::Permissions::from_mode(mode)).unwrap();
            return;
        }
        // Validation lists the folder too; the snapshot is built directly so
        // its own check is the one that refuses.
        let env = snapshots.env();
        let built = Live::build(Arc::clone(&config), &env, Some(&before), 2).map(|_| ());
        let off_runtime = Live::build_off_runtime(Arc::clone(&config), &env, Some(&before), 2)
            .await
            .map(|_| ());
        std::fs::set_permissions(unreadable, std::fs::Permissions::from_mode(mode)).unwrap();
        for result in [built, off_runtime] {
            let err = result.unwrap_err();
            let EngineError::Config(message) = &err else {
                panic!("not a config error: {err:?}");
            };
            assert!(
                message.contains("model `local`") || message.contains("model 'local'"),
                "{message}"
            );
            assert!(
                message.contains(&unreadable.display().to_string()),
                "{message}"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_unwritable_hash_cache_warns_and_the_model_still_loads() {
    let folder = tiny_vit_folder();
    let toml = local_model(folder.path());
    let snapshots = Snapshots::new();
    let previous = snapshots.first(&toml);
    let blocker = snapshots.dir.path().join("blocker");
    std::fs::write(&blocker, b"a file, not a folder").unwrap();
    let mut config = snapshots.config(&toml);
    config.app.cache_dir = Some(blocker.join("base").to_string_lossy().into_owned());
    let live = match snapshots.build(config, Some(&previous)) {
        Ok((live, _)) => live,
        Err(err) => panic!("an unwritable cache refused the config: {err}"),
    };
    assert!(!blocker.join("base").exists());
    assert_eq!(live.workers.mr1("local"), previous.workers.mr1("local"));
    load_local(&live).await.unwrap();
}
