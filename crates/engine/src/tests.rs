//! Engine-level tests against a real SQLite store. No model is ever loaded: these
//! cover lifecycle paths (recovery, cancellation, cleanup) that run without
//! inference.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_config::{Config, DatabaseConfig, SqliteConfig};
use apollo_domain::{
    ErrorKind, Input, Item, ItemState, MediaKind, ModelResult, ModelState, Task, TaskState,
};
use apollo_storage::{Fence, Storage, TaskQuery};

use crate::{Engine, EngineError, Run, Submission};

/// What a planted terminal write records about the finished webhook:
/// pending, for any receiver, nobody's to deliver.
const PLANTED: apollo_storage::Delivery<'static> = apollo_storage::Delivery::Open { target: None };

struct Fixture {
    engine: Engine,
    storage: Arc<dyn Storage>,
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    fixture_with("").await
}

/// A fixture whose config also has the `models` / `pipelines` TOML given.
/// Models are never loaded, so their repos need not exist.
async fn fixture_with(toml: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    Fixture {
        engine,
        storage,
        _dir: dir,
    }
}

/// `toml` with the database and cache directory in `dir`.
fn config_in(dir: &tempfile::TempDir, toml: &str) -> Config {
    let mut config = apollo_config::load::from_str(toml).unwrap();
    config.validate().unwrap();
    config.database = DatabaseConfig {
        sqlite: Some(SqliteConfig {
            path: dir.path().join("apollo.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
    config
}

fn task(id: &str, state: TaskState, item_state: ItemState, upload: Option<PathBuf>) -> Task {
    let input = match upload {
        Some(path) => Input::Bytes {
            path,
            kind: MediaKind::Image,
        },
        None => image(),
    };
    let mut item = Item::new(input, vec!["m".into()], None);
    item.state = item_state;
    let mut task = Task::new(id, vec![item], None);
    task.state = state;
    task
}

fn image() -> Input {
    Input::Image(apollo_domain::Url {
        main: "https://example.com/a.png".into(),
        fallback: None,
    })
}

fn staged_upload(engine: &Engine, name: &str) -> PathBuf {
    let path = engine.ensure_upload_dir().unwrap().join(name);
    std::fs::write(&path, b"bytes").unwrap();
    path
}

#[tokio::test]
async fn poison_task_is_failed_reported_and_cleaned_up() {
    let f = fixture().await;
    let upload = staged_upload(&f.engine, "poison.bin");
    f.storage
        .create_task(
            &task(
                "t",
                TaskState::Processing,
                ItemState::Processing,
                Some(upload.clone()),
            ),
            Some(&crashed_claim()),
            None,
        )
        .await
        .unwrap();
    // Three crashes already happened; this recovery is the fourth attempt.
    for _ in 0..3 {
        f.storage.increment_attempts("t").await.unwrap();
    }

    assert_eq!(f.engine.recover().await.unwrap(), 0);

    let t = f.storage.get_task("t").await.unwrap().unwrap();
    assert_eq!(t.state, TaskState::Failed);
    assert_eq!(t.items[0].state, ItemState::Failed);
    assert_eq!(t.items[0].error.as_ref().unwrap().kind, ErrorKind::Internal);
    assert_eq!(t.items[0].results["m"].state, ModelState::Failed);
    assert!(!upload.exists(), "poison task's upload should be removed");
}

#[tokio::test]
async fn cancel_never_overwrites_a_finished_task() {
    let f = fixture().await;
    f.storage
        .create_task(
            &task("q", TaskState::Queued, ItemState::Queued, None),
            None,
            None,
        )
        .await
        .unwrap();
    f.storage
        .create_task(
            &task("c", TaskState::Completed, ItemState::Completed, None),
            None,
            None,
        )
        .await
        .unwrap();

    f.engine.cancel("q").await.unwrap();
    f.engine.cancel("c").await.unwrap();
    let q = f.storage.get_task("q").await.unwrap().unwrap();
    let c = f.storage.get_task("c").await.unwrap().unwrap();
    assert_eq!(q.state, TaskState::Cancelled);
    assert_eq!(c.state, TaskState::Completed);

    assert!(matches!(
        f.engine.cancel("missing").await,
        Err(EngineError::UnknownTask(_))
    ));
}

#[tokio::test]
async fn cancelled_task_upload_is_removed_once_its_item_stops() {
    let f = fixture().await;
    let upload = staged_upload(&f.engine, "cancel.bin");
    f.storage
        .create_task(
            &task(
                "t",
                TaskState::Processing,
                ItemState::Processing,
                Some(upload.clone()),
            ),
            None,
            None,
        )
        .await
        .unwrap();

    f.engine.cancel("t").await.unwrap();
    // The item is still running: its upload must survive.
    f.engine.rollup_task_state("t").await;
    assert!(upload.exists());

    // The item reaches its cancellation checkpoint (what cancel_item persists).
    f.storage
        .set_item_state(
            "t",
            0,
            ItemState::Cancelled,
            None,
            Fence::Unchecked,
            PLANTED,
        )
        .await
        .unwrap();
    f.engine.rollup_task_state("t").await;
    assert!(
        !upload.exists(),
        "cancelled task's upload should be removed"
    );
    let t = f.storage.get_task("t").await.unwrap().unwrap();
    assert_eq!(t.state, TaskState::Cancelled);
}

/// The claim of a run that crashed: never handed back.
fn crashed_claim() -> apollo_storage::Lease<'static> {
    apollo_storage::Lease {
        token: "crashed",
        node: "gone",
        process: "p",
        ttl: Duration::from_secs(60),
    }
}

#[tokio::test]
async fn shutdown_hands_back_only_its_own_claims() {
    let f = fixture().await;
    f.storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            Some(&crashed_claim()),
            None,
        )
        .await
        .unwrap();
    // And one this engine runs.
    let mine = apollo_storage::Lease {
        token: "mine",
        node: f.engine.node(),
        ..crashed_claim()
    };
    f.storage
        .create_task(
            &task("m", TaskState::Processing, ItemState::Processing, None),
            Some(&mine),
            None,
        )
        .await
        .unwrap();
    let _run = f
        .engine
        .register("m", "mine".into(), Instant::now())
        .unwrap();

    f.engine.shutdown().await;

    // Its own was handed back: taking it counts no attempt.
    let later = apollo_storage::Lease {
        token: "later",
        ..crashed_claim()
    };
    assert_eq!(
        f.storage
            .claim_task(
                "m",
                &later,
                apollo_storage::ClaimMode::Force,
                Duration::ZERO
            )
            .await
            .unwrap(),
        Some(0)
    );

    // Not this engine's claim: still a crash's, so taking it over counts one.
    let next = apollo_storage::Lease {
        token: "next",
        ..crashed_claim()
    };
    let attempts = f
        .storage
        .claim_task("t", &next, apollo_storage::ClaimMode::Force, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(attempts, Some(1));
}

#[tokio::test]
async fn shutdown_hands_back_claims_of_stopped_runs() {
    let f = fixture().await;
    let mine = apollo_storage::Lease {
        token: "stopped",
        node: f.engine.node(),
        ..crashed_claim()
    };
    f.storage
        .create_task(
            &task("s", TaskState::Processing, ItemState::Processing, None),
            Some(&mine),
            None,
        )
        .await
        .unwrap();
    // A run stopped for want of a renewal, which has ended, its claim not
    // handed back yet.
    f.engine
        .inner
        .unreleased
        .lock()
        .unwrap()
        .push(apollo_storage::Held {
            task_id: "s".into(),
            token: "stopped".into(),
        });

    f.engine.shutdown().await;

    let later = apollo_storage::Lease {
        token: "later",
        ..crashed_claim()
    };
    assert_eq!(
        f.storage
            .claim_task(
                "s",
                &later,
                apollo_storage::ClaimMode::Force,
                Duration::ZERO
            )
            .await
            .unwrap(),
        Some(0),
        "handed back at shutdown: taking it counts no attempt"
    );
}

#[tokio::test]
async fn upload_dir_is_private() {
    let f = fixture().await;
    let dir = f.engine.ensure_upload_dir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
    assert!(dir.ends_with("uploads"));
}

#[tokio::test]
async fn status_reports_tasks_queue_and_models() {
    let f = fixture().await;
    f.storage
        .create_task(
            &task("q", TaskState::Queued, ItemState::Queued, None),
            None,
            None,
        )
        .await
        .unwrap();
    f.storage
        .create_task(
            &task("c", TaskState::Completed, ItemState::Completed, None),
            None,
            None,
        )
        .await
        .unwrap();
    f.storage
        .create_task(
            &task("c2", TaskState::Completed, ItemState::Completed, None),
            None,
            None,
        )
        .await
        .unwrap();

    let s = f.engine.status().await;
    let stored = s.stored.expect("the database answered");
    assert_eq!(
        stored.tasks,
        crate::TaskCounts {
            queued: 1,
            completed: 2,
            ..Default::default()
        }
    );
    assert_eq!(
        (s.items_in_flight, s.slots_busy, s.slots_waiting),
        (0, 0, 0)
    );
    assert!(s.slots_total >= 1);
    assert_eq!(stored.webhooks_pending, None, "no webhook configured");
    assert!(s.models.is_empty(), "fixture configures no models");
}

#[tokio::test]
async fn a_repeated_request_id_returns_the_existing_task() {
    let f = fixture().await;
    let mut earlier = task("earlier", TaskState::Completed, ItemState::Completed, None);
    earlier.request_id = Some("order-7".into());
    earlier.owner = Some("alice".into());
    f.storage.create_task(&earlier, None, None).await.unwrap();

    // The lookup comes first, so even a submission that would not validate
    // (no such model) gets the earlier task back.
    let submission = |rid: &str| Submission {
        input: image(),
        run: Run::Models(vec!["nope".into()]),
        metadata: Default::default(),
        request_id: Some(rid.into()),
        content_hash: None,
    };
    let same = f
        .engine
        .submit(submission("order-7"), Some("alice".into()))
        .await
        .unwrap();
    assert_eq!(
        same,
        crate::Submitted {
            id: "earlier".into(),
            existing: true
        }
    );
    // Another caller's key, or a new key, is a new submission.
    for (rid, owner) in [("order-7", Some("bob")), ("order-8", Some("alice"))] {
        let err = f
            .engine
            .submit(submission(rid), owner.map(str::to_string))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::UnknownModel(_)), "{err}");
    }
}

const PIPELINE: &str = r#"
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
    [models.category]
    architecture = "siglip"
    repo = "test/siglip"
    labels = ["food", "sports"]
    trigger = { labels = [1], threshold = 0.7 }
    video_strategy = "s"
    [models.general]
    architecture = "vit"
    repo = "test/general"
    enabled = false

    [strategies.s]
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 4

    [pipelines.moderation]
    steps = [
        { model = "nsfw", order = 1, stop_if = { labels = [1], threshold = 0.85 } },
        { model = ["category"], order = 2 },
    ]
"#;

#[tokio::test]
async fn submissions_are_checked_against_models_and_pipelines() {
    let f = fixture_with(PIPELINE).await;
    let check = |run: Run| f.engine.check_submission(&image(), &run);

    check(Run::Pipeline("moderation".into())).unwrap();
    check(Run::Models(vec!["nsfw".into(), "category".into()])).unwrap();
    assert!(matches!(
        check(Run::Pipeline("nope".into())),
        Err(EngineError::Config(_))
    ));
    assert!(matches!(
        check(Run::Models(vec!["nsfw".into(), "nsfw".into()])),
        Err(EngineError::Incompatible(_))
    ));
    assert!(matches!(
        check(Run::Models(vec!["general".into()])),
        Err(EngineError::Incompatible(_))
    ));
}

#[tokio::test]
async fn the_catalog_lists_models_labels_and_pipelines() {
    let f = fixture_with(PIPELINE).await;
    let catalog = f.engine.catalog().await.unwrap();

    let names: Vec<&str> = catalog.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["category", "general", "nsfw"]);
    let category = &catalog.models[0];
    assert_eq!(category.accepts, [MediaKind::Image, MediaKind::Video]);
    let labels: Vec<(u32, &str)> = category
        .labels
        .iter()
        .map(|l| (l.id, l.name.as_str()))
        .collect();
    assert_eq!(labels, [(0, "food"), (1, "sports")]);
    assert_eq!(category.trigger.as_ref().unwrap().labels, [1]);
    assert!(!category.loaded);
    // A vit model that was never downloaded: no labels, and nothing fetched.
    let nsfw = &catalog.models[2];
    assert!(nsfw.labels.is_empty());
    assert_eq!(nsfw.accepts, [MediaKind::Image]);
    assert!(!catalog.models[1].enabled);

    let p = &catalog.pipelines[0];
    assert_eq!(p.name, "moderation");
    assert_eq!(p.steps[0].models, ["nsfw"]);
    let gate = p.steps[0].stop_if.as_ref().unwrap();
    assert_eq!(gate.model, "nsfw");
    assert_eq!(gate.trigger.labels, [1]);
    assert_eq!(p.steps[1].models, ["category"]);
    assert!(p.steps[1].stop_if.is_none());

    // The revisions new results and tasks would record; none for a disabled
    // model (it gives none).
    let config = f.engine.config();
    for m in [&catalog.models[0], nsfw] {
        assert_eq!(
            m.config_revision.as_deref(),
            f.engine.config_revision(&m.name).as_deref(),
        );
        assert!(m.config_revision.as_deref().unwrap().starts_with("cfg1:"));
    }
    assert_eq!(catalog.models[1].config_revision, None);
    assert_eq!(
        p.revision,
        apollo_inference::pipeline_revision(&config.pipelines["moderation"])
    );
}

#[tokio::test]
async fn a_watch_follows_a_task_until_it_finishes() {
    let f = fixture().await;
    // Writes through the engine's storage are announced.
    let storage = f.engine.inner.storage.clone();
    storage
        .create_task(
            &task("w", TaskState::Queued, ItemState::Queued, None),
            None,
            None,
        )
        .await
        .unwrap();

    let mut watch = f.engine.watch("w");
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Queued
    );

    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        storage
            .set_item_state(
                "w",
                0,
                ItemState::Processing,
                None,
                Fence::Unchecked,
                PLANTED,
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let done = ModelResult::skipped();
        storage
            .upsert_model_result("w", 0, "m", &done, Fence::Unchecked)
            .await
            .unwrap();
        storage
            .set_item_state(
                "w",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED,
            )
            .await
            .unwrap();
        storage
            .set_task_state("w", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap();
    });

    // Each write is announced: the watch keeps up well within the time it
    // would take to read the task again on its own.
    let mut states = Vec::new();
    tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(t) = watch.next().await.unwrap() {
            states.push(t.state);
        }
    })
    .await
    .expect("announced changes arrive at once");
    writer.await.unwrap();
    assert_eq!(states.last(), Some(&TaskState::Completed));
    assert!(states.len() >= 2, "{states:?}");
    assert!(watch.next().await.unwrap().is_none());
}

#[tokio::test]
async fn waiting_returns_the_finished_task_or_the_latest_state() {
    let f = fixture().await;
    let storage = f.engine.inner.storage.clone();
    for id in ["slow", "fast"] {
        storage
            .create_task(
                &task(id, TaskState::Processing, ItemState::Processing, None),
                None,
                None,
            )
            .await
            .unwrap();
    }

    // Nothing happens to "slow": the wait ends with its current state.
    let started = std::time::Instant::now();
    let slow = f
        .engine
        .wait_for("slow", Duration::from_millis(100))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slow.state, TaskState::Processing);
    assert!(started.elapsed() >= Duration::from_millis(100));

    // "fast" finishes well within its wait, which returns at once.
    let s = storage.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        s.set_task_state("fast", TaskState::Failed, Fence::Unchecked)
            .await
            .unwrap();
    });
    let started = std::time::Instant::now();
    let fast = f
        .engine
        .wait_for("fast", Duration::from_secs(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fast.state, TaskState::Failed);
    // Announced, so well before a watch would read it again anyway.
    assert!(started.elapsed() < Duration::from_secs(1));

    assert!(
        f.engine
            .wait_for("missing", Duration::from_millis(10))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_reload_keeps_unchanged_models_and_replaces_changed_ones() {
    let f = fixture_with(PIPELINE).await;
    let before = f.engine.live();
    let handle = |live: &crate::live::Live, m: &str| live.registry.get(m).unwrap();

    // nsfw: only its timeout and admission limit change (read per use) -> kept.
    // category: its labels change (baked into the loaded model) -> reloaded.
    // general: enabled now -> added. A new strategy and pipeline, too.
    let changed = PIPELINE
        .replace(
            "repo = \"test/nsfw\"",
            "repo = \"test/nsfw\"\n    timeout = 99\n    max_pending = 3",
        )
        .replace(
            "labels = [\"food\", \"sports\"]",
            "labels = [\"food\", \"sports\", \"art\"]",
        )
        .replace("enabled = false", "enabled = true");
    let report = f
        .engine
        .reload(config_in(&f._dir, &changed), None)
        .await
        .unwrap();
    assert_eq!(report.generation, 2);
    assert_eq!(report.models.kept, ["nsfw"]);
    assert_eq!(report.models.reloaded, ["category"]);
    assert_eq!(report.models.added, ["general"]);
    assert!(report.models.removed.is_empty());
    assert!(report.restart_required.is_empty());

    let after = f.engine.live();
    assert!(Arc::ptr_eq(
        &handle(&before, "nsfw"),
        &handle(&after, "nsfw")
    ));
    assert!(!Arc::ptr_eq(
        &handle(&before, "category"),
        &handle(&after, "category")
    ));
    assert_eq!(after.config.models["nsfw"].timeout, 99);
    assert_eq!(after.config.models["nsfw"].max_pending, 3);
    assert_eq!(f.engine.config_generation().0, 2);

    // The new labels are listed at once.
    let catalog = f.engine.catalog().await.unwrap();
    let category = catalog
        .models
        .iter()
        .find(|m| m.name == "category")
        .unwrap();
    assert_eq!(category.labels.len(), 3);

    // Removing a model (and the pipeline that used it).
    let removed = changed
        .split("[models.general]")
        .next()
        .unwrap()
        .to_string()
        + "\n[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n";
    let report = f
        .engine
        .reload(config_in(&f._dir, &removed), None)
        .await
        .unwrap();
    assert_eq!(report.models.removed, ["general"]);
    assert_eq!(report.models.kept, ["category", "nsfw"]);
    assert!(f.engine.live().registry.get("general").is_none());
    assert!(matches!(
        f.engine
            .check_submission(&image(), &Run::Pipeline("moderation".into())),
        Err(EngineError::Config(_))
    ));
}

#[tokio::test]
async fn a_task_keeps_the_config_it_started_with() {
    let f = fixture_with(PIPELINE).await;
    let pinned = f.engine.pinned();
    let without_nsfw = PIPELINE
        .replace(
            "[models.nsfw]\n    architecture = \"vit\"\n    repo = \"test/nsfw\"\n",
            "",
        )
        .replace(
            "{ model = \"nsfw\", order = 1, stop_if = { labels = [1], threshold = 0.85 } },\n",
            "",
        )
        .replace("order = 2", "order = 1");
    f.engine
        .reload(config_in(&f._dir, &without_nsfw), None)
        .await
        .unwrap();
    // The current config lost nsfw; a handle pinned before still has it.
    assert!(f.engine.live().registry.get("nsfw").is_none());
    assert!(pinned.live().registry.get("nsfw").is_some());
    assert_eq!(pinned.config_generation().0, 1);
}

#[tokio::test]
async fn restart_only_changes_are_reported_and_invalid_configs_rejected() {
    let f = fixture_with(PIPELINE).await;
    let mut config = config_in(&f._dir, PIPELINE);
    config.app.port += 1;
    config.app.max_retries += 5;
    let report = f.engine.reload(config, None).await.unwrap();
    assert_eq!(report.restart_required, ["app.port"]);
    let defaults = apollo_config::load::from_str("").unwrap().app;
    let live = f.engine.config();
    assert_eq!(live.app.port, defaults.port);
    assert_eq!(live.app.max_retries, defaults.max_retries + 5);

    // An invalid config (unknown strategy) changes nothing.
    let bad = PIPELINE.replace("video_strategy = \"s\"", "video_strategy = \"nope\"");
    let bad: Config = apollo_config::load::from_str(&bad).unwrap();
    let err = f.engine.reload(bad, None).await.unwrap_err();
    assert!(matches!(err, EngineError::Config(_)), "{err}");
    assert_eq!(f.engine.config_generation().0, 2);
    // So does one without models.
    let empty: Config = apollo_config::load::from_str("").unwrap();
    assert!(f.engine.reload(empty, None).await.is_err());
    assert_eq!(f.engine.config_generation().0, 2);
}

#[tokio::test]
async fn metrics_render_in_the_prometheus_format() {
    let f = fixture_with(PIPELINE).await;
    // A rejected submission is counted.
    let bad = Submission {
        input: image(),
        run: Run::Models(vec!["nope".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    assert!(f.engine.submit(bad, None).await.is_err());
    f.engine.note_refused("metrics");
    let text = f.engine.metrics_text().await;
    for line in [
        "# TYPE apollo_build_info gauge",
        "apollo_submissions_total{outcome=\"invalid\"} 1",
        "apollo_listener_refused_total{listener=\"metrics\"} 1",
        // Each listener's series is there before its first refusal.
        "apollo_listener_refused_total{listener=\"health\"} 0",
        "apollo_listener_refused_total{listener=\"agent\"} 0",
        "apollo_config_generation 1",
        "# TYPE apollo_ready gauge",
        "apollo_ready 1",
        "apollo_lifecycle_phase{phase=\"starting\"} 0",
        "apollo_lifecycle_phase{phase=\"serving\"} 1",
        "apollo_lifecycle_phase{phase=\"draining\"} 0",
        "apollo_drained 0",
        "apollo_ready_strict 1",
        "apollo_degraded{reason=\"load\"} 0",
        "apollo_degraded{reason=\"database\"} 0",
        "# TYPE apollo_model_utilization gauge",
        "apollo_model_loaded{model=\"nsfw\"} 0",
        "apollo_metrics_database_ok 1",
        "apollo_tasks{state=\"queued\"} 0",
        "# TYPE apollo_model_batch_seconds histogram",
        "apollo_fetch_seconds_bucket{le=\"+Inf\"} 0",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    // Idle: only the memory in use (against the fixture's cap) counts, once
    // the sampler has read it, and the weight follows in steps of 5.
    let value = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("no {name} in\n{text}"))
    };
    let (utilization, weight) = (value("apollo_utilization"), value("apollo_lb_weight"));
    assert!(utilization < 0.5, "{text}");
    assert_eq!(weight, 5.0 * (20.0 * (1.0 - utilization)).round(), "{text}");
    // SQLite: no shared database to be in touch with.
    assert!(!has_family(&text, "apollo_database_up"), "{text}");
    assert!(
        !has_family(&text, "apollo_database_last_contact_seconds"),
        "{text}"
    );
    // Every sample line is `name{labels} value` with a numeric value.
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let value = line.rsplit(' ').next().unwrap();
        assert!(
            value.parse::<f64>().is_ok() || value == "+Inf",
            "bad sample {line:?}"
        );
    }

    // Drained by hand: no longer ready, still serving.
    assert!(f.engine.lifecycle().set_drained(true));
    let text = f.engine.metrics_text().await;
    for line in [
        "apollo_drained 1",
        "apollo_ready 0",
        "apollo_ready_strict 0",
        "apollo_lb_weight 0",
        "apollo_lifecycle_phase{phase=\"serving\"} 1",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    assert!(f.engine.lifecycle().set_drained(false));
    let text = f.engine.metrics_text().await;
    for line in ["apollo_drained 0", "apollo_ready 1"] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }

    // Draining: no longer ready.
    assert!(f.engine.lifecycle().drain());
    let text = f.engine.metrics_text().await;
    for line in [
        "apollo_ready 0",
        "apollo_ready_strict 0",
        "apollo_lb_weight 0",
        "apollo_lifecycle_phase{phase=\"serving\"} 0",
        "apollo_lifecycle_phase{phase=\"draining\"} 1",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
}

#[tokio::test]
async fn a_model_loads_the_files_read_when_the_config_was_applied() {
    let files = tempfile::tempdir().unwrap();
    let list = files.path().join("blocklist.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let toml = format!(
        "[models.blocklist]\narchitecture = \"pdq\"\nhash_list = \"{}\"\ncategories = {{ 1 = \"known\" }}\n",
        list.display()
    );
    let f = fixture_with(&toml).await;

    // The file changes on disk, without a reload: the model still loads the
    // list that was validated.
    std::fs::write(&list, "not a hash list\n").unwrap();
    f.engine.load_model("blocklist").await.unwrap();

    // A reload reads the file again, and rejects it.
    let mut again = apollo_config::load::from_str(&toml).unwrap();
    again.database = f.engine.config().database.clone();
    again.app.cache_dir = f.engine.config().app.cache_dir.clone();
    let err = f.engine.reload(again, None).await.unwrap_err();
    assert!(err.to_string().contains("blocklist.txt`: line 1"), "{err}");
}

#[tokio::test]
async fn text_and_image_models_only_take_their_own_input() {
    let f = fixture_with(
        r#"
        [limits]
        max_text = "10b"
        [models.toxicity]
        architecture = "bert"
        repo = "test/toxic-bert"
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
        "#,
    )
    .await;
    let text = Input::Text("hello".into());
    let check = |input: &Input, model: &str| {
        f.engine
            .check_submission(input, &Run::Models(vec![model.into()]))
    };
    check(&text, "toxicity").unwrap();
    for (input, model, needle) in [
        (
            &text,
            "nsfw",
            "is an image model and does not take text input",
        ),
        (
            &image(),
            "toxicity",
            "is a text model and does not take image input",
        ),
        (
            &Input::Text("a much longer text".into()),
            "toxicity",
            "over the 10-byte limit",
        ),
    ] {
        let err = check(input, model).unwrap_err().to_string();
        assert!(err.contains(needle), "{err}");
    }

    let catalog = f.engine.catalog().await.unwrap();
    let toxicity = catalog
        .models
        .iter()
        .find(|m| m.name == "toxicity")
        .unwrap();
    assert_eq!(toxicity.accepts, [MediaKind::Text]);
}

const OCR_PIPELINE: &str = r#"
    [models.ocr]
    architecture = "paddleocr_vl"
    repo = "test/ocr"
    video_strategy = "s"
    [models.toxicity]
    architecture = "bert"
    repo = "test/toxic-bert"

    [strategies.s]
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 4

    [pipelines.read_and_check]
    steps = [
        { model = "ocr", order = 1 },
        { model = "toxicity", order = 2, input = "ocr" },
    ]
"#;

#[tokio::test]
async fn a_pipeline_classifies_the_text_an_earlier_step_reads() {
    let f = fixture_with(OCR_PIPELINE).await;
    let check = |input: &Input, run: Run| f.engine.check_submission(input, &run);
    let video = Input::Video(apollo_domain::Url {
        main: "https://example.com/a.mp4".into(),
        fallback: None,
    });
    // The text model takes the text the OCR model reads, so the pipeline
    // takes what the OCR model takes: images and video.
    let pipeline = || Run::Pipeline("read_and_check".into());
    check(&image(), pipeline()).unwrap();
    check(&video, pipeline()).unwrap();
    check(&image(), Run::Models(vec!["ocr".into()])).unwrap();
    for (input, run, needle) in [
        (
            Input::Text("hi".into()),
            pipeline(),
            "is an image model and does not take text input",
        ),
        (
            image(),
            Run::Models(vec!["toxicity".into()]),
            "is a text model and does not take image input",
        ),
    ] {
        let err = check(&input, run).unwrap_err().to_string();
        assert!(err.contains(needle), "{err}");
    }

    let catalog = f.engine.catalog().await.unwrap();
    let ocr = catalog.models.iter().find(|m| m.name == "ocr").unwrap();
    assert_eq!(ocr.output, apollo_domain::OutputKind::Text);
    assert_eq!(ocr.accepts, [MediaKind::Image, MediaKind::Video]);
    assert!(ocr.labels.is_empty());
    let steps = &catalog.pipelines[0].steps;
    assert_eq!(steps[0].input, None);
    assert_eq!(steps[1].input.as_deref(), Some("ocr"));
}

const LIMITED: &str = r#"
    [app]
    max_pending = 4
    [models.ocr]
    architecture = "vit"
    repo = "test/ocr"
    max_pending = 2
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
"#;

#[tokio::test]
async fn a_model_limit_refuses_only_that_models_work() {
    let f = fixture_with(LIMITED).await;
    let labels = |names: &[&str]| {
        names
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
    };
    let reason = |r: Result<crate::Reservation, EngineError>| match r {
        Err(EngineError::Overloaded { reason, .. }) => Some(reason),
        Err(e) => panic!("unexpected error {e}"),
        Ok(_) => None,
    };
    let ocr = Run::Models(labels(&["ocr"]));

    // Two OCR inputs fill its limit; the third is refused, nsfw still fits.
    let first = f.engine.reserve(&labels(&["ocr"])).unwrap();
    let _second = f.engine.reserve(&labels(&["ocr"])).unwrap();
    assert_eq!(
        reason(f.engine.reserve(&labels(&["ocr"]))),
        Some(crate::Overload::Model)
    );
    assert!(matches!(
        f.engine.check_submission(&image(), &ocr),
        Err(EngineError::Overloaded {
            reason: crate::Overload::Model,
            ..
        })
    ));
    let nsfw = f.engine.reserve(&labels(&["nsfw"])).unwrap();
    // An input running both models counts toward both.
    assert_eq!(
        reason(f.engine.reserve(&labels(&["nsfw", "ocr"]))),
        Some(crate::Overload::Model)
    );

    let status = f.engine.status().await;
    let admitted = |label: &str| {
        status
            .models
            .iter()
            .find(|m| m.label == label)
            .unwrap()
            .admitted
    };
    assert_eq!(
        (status.items_in_flight, admitted("ocr"), admitted("nsfw")),
        (3, 2, 1)
    );

    // A finished input gives its place back.
    drop(first);
    f.engine.check_submission(&image(), &ocr).unwrap();
    let _third = f.engine.reserve(&labels(&["ocr"])).unwrap();

    // [app].max_pending (4) still caps the total, whatever the model.
    let _fourth = f.engine.reserve(&labels(&["nsfw"])).unwrap();
    assert_eq!(
        reason(f.engine.reserve(&labels(&["nsfw"]))),
        Some(crate::Overload::Queue)
    );

    drop(nsfw);
    let text = f.engine.metrics_text().await;
    assert!(
        text.contains("apollo_submissions_overloaded_total{reason=\"model\"} 1"),
        "{text}"
    );
    assert!(
        text.contains("apollo_model_items_admitted{model=\"ocr\"} 2"),
        "{text}"
    );
}

/// An engine on `LIMITED` whose task writes wait for `release`.
async fn held_engine(
    fail: bool,
) -> (
    Engine,
    Arc<dyn Storage>,
    Arc<tokio::sync::Semaphore>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, LIMITED);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let (held, release) = crate::testing::HeldCreate::new(storage.clone(), fail);
    let engine = Engine::new(Arc::new(config), Arc::new(held), None);
    (engine, storage, release, dir)
}

/// A submission that fails its fetch at once (local files are refused), so
/// its task finishes without a model or the network.
fn local_file_submission() -> Submission {
    Submission {
        input: Input::Image(apollo_domain::Url {
            main: "file:///nonexistent/apollo-test.png".into(),
            fallback: None,
        }),
        run: Run::Models(vec!["nsfw".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    }
}

async fn in_flight_drops_to_zero(engine: &Engine) {
    for _ in 0..200 {
        if engine.status().await.items_in_flight == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("in_flight never returned to 0");
}

#[tokio::test]
async fn a_submission_dropped_while_storing_still_runs_its_task() {
    let (engine, storage, release, _dir) = held_engine(false).await;

    // The client gives up while the task is being written.
    let gave_up = tokio::time::timeout(
        Duration::from_millis(100),
        engine.submit(local_file_submission(), None),
    )
    .await;
    assert!(
        gave_up.is_err(),
        "the write is held, so the submit can't finish"
    );
    assert_eq!(engine.status().await.items_in_flight, 1);

    // The write then finishes, the task runs to its end, and the reservation
    // comes back.
    release.add_permits(1);
    in_flight_drops_to_zero(&engine).await;
    let tasks = storage.load_incomplete_tasks().await.unwrap();
    assert!(tasks.is_empty(), "nothing is left unrun: {tasks:?}");
    let all = storage
        .list_tasks(&TaskQuery {
            owner: None,
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        })
        .await
        .unwrap();
    assert_eq!(all.tasks.len(), 1);
    assert_eq!(
        all.tasks[0].state,
        TaskState::Failed,
        "local files are refused"
    );
}

#[tokio::test]
async fn a_task_that_cant_be_stored_gives_its_reservation_back() {
    let (engine, _storage, release, _dir) = held_engine(true).await;
    release.add_permits(1);
    let err = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Storage(_)), "{err}");
    assert_eq!(engine.status().await.items_in_flight, 0);

    // Also when the caller went away before the write failed.
    let gave_up = tokio::time::timeout(
        Duration::from_millis(100),
        engine.submit(local_file_submission(), None),
    )
    .await;
    assert!(gave_up.is_err());
    release.add_permits(1);
    in_flight_drops_to_zero(&engine).await;
}

#[tokio::test]
async fn a_cancelled_item_waiting_for_a_slot_gives_back_its_place() {
    let f = fixture_with(
        r#"
        [app]
        max_concurrent = 1
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
        max_pending = 1
        "#,
    )
    .await;
    // The only slot is taken, so the submitted item waits for it.
    let held = f.engine.inner.gate.clone().acquire(0).await;
    let task = f
        .engine
        .submit(local_file_submission(), None)
        .await
        .unwrap();
    for _ in 0..200 {
        if f.engine.status().await.slots_waiting == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        f.engine.status().await.slots_waiting,
        1,
        "the item is waiting for the slot"
    );
    assert!(matches!(
        f.engine
            .check_submission(&image(), &Run::Models(vec!["nsfw".into()])),
        Err(EngineError::Overloaded { .. })
    ));

    // Cancelling frees its place at once, though no slot has come free.
    f.engine.cancel(&task.id).await.unwrap();
    in_flight_drops_to_zero(&f.engine).await;
    let status = f.engine.status().await;
    assert_eq!((status.slots_busy, status.slots_waiting), (1, 0));
    f.engine
        .check_submission(&image(), &Run::Models(vec!["nsfw".into()]))
        .unwrap();
    let stored = f.storage.get_task(&task.id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Cancelled);
    assert_eq!(stored.items[0].state, ItemState::Cancelled);

    drop(held);
    assert_eq!(f.engine.status().await.slots_busy, 0);
}

#[tokio::test]
async fn a_repeat_waits_for_a_dropped_submission_to_be_stored() {
    let (engine, storage, release, _dir) = held_engine(false).await;
    let keyed = || Submission {
        request_id: Some("r".into()),
        ..local_file_submission()
    };

    // The first caller gives up while its task is being stored.
    let gave_up =
        tokio::time::timeout(Duration::from_millis(100), engine.submit(keyed(), None)).await;
    assert!(gave_up.is_err());

    // A repeat, and the server's lookup, wait for that store rather than
    // treating the repeat as new.
    let repeat = tokio::spawn({
        let engine = engine.clone();
        async move { engine.submit(keyed(), None).await }
    });
    let lookup = tokio::spawn({
        let engine = engine.clone();
        async move { engine.find_request_settled(None, "r").await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!repeat.is_finished() && !lookup.is_finished());
    // Another key doesn't wait for that store.
    let other = tokio::time::timeout(
        Duration::from_millis(500),
        engine.find_request_settled(None, "other"),
    )
    .await
    .expect("an unrelated key isn't blocked");
    assert_eq!(other.unwrap(), None);

    release.add_permits(1); // only the first store; the repeat stores nothing
    // Bounded, so a broken lock fails here instead of hanging on the held store.
    let repeat = tokio::time::timeout(Duration::from_secs(10), repeat)
        .await
        .expect("the repeat finished")
        .unwrap()
        .unwrap();
    assert!(repeat.existing, "{repeat:?}");
    let stored = storage.find_task_by_request(None, "r").await.unwrap();
    assert_eq!(stored.as_deref(), Some(repeat.id.as_str()));
    assert_eq!(lookup.await.unwrap().unwrap(), stored);
    in_flight_drops_to_zero(&engine).await;
}

#[tokio::test]
async fn a_cancel_landing_with_a_slot_wins() {
    let f = fixture_with("[app]\nmax_concurrent = 1\n").await;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for _ in 0..50 {
        let held = f.engine.inner.gate.clone().acquire(0).await;
        let mut wait = Box::pin(f.engine.slot_or_cancel(0, &cancel));
        assert!(futures::poll!(wait.as_mut()).is_pending());
        // The cancel and the free slot both arrive before the wait runs again.
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        f.engine.inner.cancelled.notify_waiters();
        drop(held);
        assert!(
            wait.await.is_none(),
            "a cancelled item never takes the slot"
        );
        assert_eq!(
            f.engine.inner.gate.snapshot(),
            (1, 0, 0),
            "and it isn't lost"
        );
        cancel.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_cancel_ends_a_retry_backoff_at_once() {
    let f = fixture().await;
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sleeping = tokio::spawn({
        let engine = f.engine.clone();
        let cancel = cancel.clone();
        async move {
            engine
                .sleep_or_cancel(Duration::from_secs(30), &cancel)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    f.engine.inner.cancelled.notify_waiters();
    let cancelled = tokio::time::timeout(Duration::from_secs(2), sleeping)
        .await
        .expect("the backoff ended on cancel")
        .unwrap();
    assert!(cancelled);
    // Uncancelled, it sleeps the whole time.
    let plain = std::sync::atomic::AtomicBool::new(false);
    assert!(
        !f.engine
            .sleep_or_cancel(Duration::from_millis(20), &plain)
            .await
    );
}

const NSFW_ONLY: &str = r#"
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
"#;

/// Run `task` as resumed work (the way `recover` starts it), to its end: the
/// run claims it first, if it still may (otherwise its claim is one nobody
/// stored, and its writes are fenced out).
async fn run_resumed(engine: &Engine, task: Task) {
    let token = uuid::Uuid::new_v4().to_string();
    let sent = Instant::now();
    let _ = engine
        .inner
        .storage
        .claim_task(
            &task.id,
            &engine.lease(&token),
            apollo_storage::ClaimMode::Force,
            Duration::ZERO,
        )
        .await
        .unwrap();
    let run = engine.register(&task.id, token, sent).unwrap();
    let reservations = task
        .items
        .iter()
        .map(|item| engine.reserve_resumed(&item.models))
        .collect();
    engine.run_task(task, run, reservations).await;
}

#[tokio::test]
async fn a_late_runner_leaves_a_finished_task_as_it_ended() {
    let f = fixture_with(NSFW_ONLY).await;
    let late = |id: &str| {
        let mut t = task(id, TaskState::Processing, ItemState::Queued, None);
        t.items[0].models = vec!["nsfw".into()];
        t.items[0].input = local_file_submission().input;
        t
    };
    // Each finished after this runner loaded it: one cancelled (elsewhere,
    // so this engine has no signal for it), one completed.
    for id in ["cancelled", "completed"] {
        f.storage.create_task(&late(id), None, None).await.unwrap();
    }
    assert!(f.storage.cancel_task_if_active("cancelled").await.unwrap());
    assert!(
        f.storage
            .set_task_state("completed", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap()
    );

    for id in ["cancelled", "completed"] {
        run_resumed(&f.engine, late(id)).await;
    }
    let cancelled = f.storage.get_task("cancelled").await.unwrap().unwrap();
    assert_eq!(
        cancelled.state,
        TaskState::Cancelled,
        "the start write lost"
    );
    assert!(cancelled.finished_at.is_some());
    // Its item is finished, as cancelled, without being run (its refused
    // input would have failed it).
    assert_eq!(cancelled.items[0].state, ItemState::Cancelled);
    let completed = f.storage.get_task("completed").await.unwrap().unwrap();
    assert_eq!(completed.state, TaskState::Completed);
    assert_eq!(completed.items[0].state, ItemState::Queued, "nothing ran");
    assert_eq!(f.engine.status().await.items_in_flight, 0);
}

#[tokio::test]
async fn a_late_runner_leaves_a_finished_item_alone() {
    let f = fixture_with(NSFW_ONLY).await;
    // This runner's copy says queued; meanwhile another runner finished it.
    let mut late = Task::new(
        "t",
        vec![Item::new(image(), vec!["nsfw".into()], None)],
        None,
    );
    late.items[0].input = local_file_submission().input;
    f.storage.create_task(&late, None, None).await.unwrap();
    assert!(
        f.storage
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED
            )
            .await
            .unwrap()
    );

    run_resumed(&f.engine, late).await;
    let stored = f.storage.get_task("t").await.unwrap().unwrap();
    // Had it run, its refused input would have failed it.
    assert_eq!(stored.items[0].state, ItemState::Completed);
    assert_eq!(stored.items[0].error, None);
    assert!(
        stored.items[0]
            .results
            .values()
            .all(|r| r.state != ModelState::Failed),
        "{stored:?}"
    );
    assert_eq!(stored.state, TaskState::Completed, "the rollup still runs");
}

#[tokio::test]
async fn a_keyed_tasks_id_comes_from_its_owner_and_key() {
    let id = crate::request_task_id;
    assert_eq!(id(Some("alice"), "r"), id(Some("alice"), "r"));
    let ids = [
        id(Some("alice"), "r"),
        id(Some("bob"), "r"),
        id(Some("alice"), "s"),
        id(None, "r"),
        id(Some(""), "r"),
        // Where the owner ends can't be moved into the key.
        id(Some("al"), "icer"),
    ];
    let distinct: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(distinct.len(), ids.len(), "{ids:?}");
    for i in &ids {
        uuid::Uuid::parse_str(i).unwrap();
    }

    // A task stored under the key's id after this instance looked for the
    // key (by another instance) is the one the submission gets.
    let f = fixture_with(NSFW_ONLY).await;
    let first = Task::new(
        id(None, "k"),
        vec![Item::new(image(), vec!["nsfw".into()], None)],
        None,
    );
    f.storage.create_task(&first, None, None).await.unwrap();
    let keyed = Submission {
        request_id: Some("k".into()),
        ..local_file_submission()
    };
    let got = f.engine.submit(keyed, None).await.unwrap();
    assert_eq!((got.id.as_str(), got.existing), (first.id.as_str(), true));
    assert_eq!(f.engine.status().await.items_in_flight, 0);
    let text = f.engine.metrics_text().await;
    assert!(
        text.contains("apollo_submissions_total{outcome=\"existing\"} 1"),
        "{text}"
    );
}

#[tokio::test]
async fn only_files_directly_in_the_upload_dir_are_read_or_removed() {
    let f = fixture_with(NSFW_ONLY).await;
    let dir = f.engine.ensure_upload_dir().unwrap();
    for (path, staged) in [
        (dir.join("a.bin"), true),
        (dir.join("sub").join("a.bin"), false),
        (dir.join("..").join("a.bin"), false),
        (dir.clone(), false),
        (PathBuf::from("/etc/hosts"), false),
    ] {
        assert_eq!(f.engine.is_staged_upload(&path), staged, "{path:?}");
    }

    // A task row pointing elsewhere: the file is neither read nor removed.
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("private.png");
    std::fs::write(&file, b"keep me").unwrap();
    let mut row = task(
        "t",
        TaskState::Queued,
        ItemState::Queued,
        Some(file.clone()),
    );
    row.items[0].models = vec!["nsfw".into()];
    f.storage.create_task(&row, None, None).await.unwrap();
    assert_eq!(f.engine.recover().await.unwrap(), 1);
    in_flight_drops_to_zero(&f.engine).await;
    let stored = f.storage.get_task("t").await.unwrap().unwrap();
    let error = stored.items[0].error.clone().unwrap();
    assert_eq!(error.kind, ErrorKind::Fetch, "{error:?}");
    assert!(error.message.contains("not an upload"), "{error:?}");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
}

#[tokio::test]
async fn a_watch_sees_changes_nobody_announced() {
    let f = fixture().await;
    f.storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let mut watch = f.engine.watch("t");
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Processing
    );
    // Written past this engine, as another instance would: not announced.
    f.storage
        .set_item_state(
            "t",
            0,
            ItemState::Completed,
            None,
            Fence::Unchecked,
            PLANTED,
        )
        .await
        .unwrap();
    f.storage
        .set_task_state("t", TaskState::Completed, Fence::Unchecked)
        .await
        .unwrap();
    let seen = tokio::time::timeout(Duration::from_secs(10), watch.next())
        .await
        .expect("the watch reads the task again")
        .unwrap()
        .unwrap();
    assert_eq!(seen.state, TaskState::Completed);
}

/// A webhook receiver that records each event: its kind, task and task state.
#[derive(Default)]
struct Recorder(std::sync::Mutex<Vec<(crate::EventKind, String, TaskState)>>);

#[async_trait::async_trait]
impl crate::WebhookSink for Recorder {
    async fn deliver(&self, event: &crate::TaskEvent) -> Result<(), crate::WebhookError> {
        let mut events = self.0.lock().unwrap();
        events.push((event.kind, event.task.id.clone(), event.task.state));
        Ok(())
    }

    fn target(&self) -> String {
        "test://recorder".into()
    }
}

impl Recorder {
    fn finished(&self, task_id: &str) -> Vec<TaskState> {
        let events = self.0.lock().unwrap();
        events
            .iter()
            .filter(|(kind, id, _)| *kind == crate::EventKind::Finished && id == task_id)
            .map(|(_, _, state)| *state)
            .collect()
    }
}

const NSFW: &str = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n";

#[tokio::test]
async fn a_rollup_that_fails_still_finishes_the_task_and_sends_its_finished_webhook() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(
        &dir,
        &format!("[webhook]\nurl = \"http://127.0.0.1:1\"\n{NSFW}"),
    );
    let storage = apollo_storage::open(&config.database).await.unwrap();
    // The database drops the connection each time the task's finish is written,
    // three times in a row.
    let failing = crate::testing::FailFinish::new(storage.clone(), 3);
    let sink = Arc::new(Recorder::default());
    let engine = Engine::new(Arc::new(config), Arc::new(failing), Some(sink.clone()));
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while sink.finished(&id).is_empty() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        sink.finished(&id),
        [TaskState::Failed],
        "one finished event, for the failed task"
    );
    let stored = storage.get_task(&id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Failed, "the task was rolled up");
    let pending = storage.items_pending_webhook().await.unwrap();
    assert!(pending.is_empty(), "nothing left pending: {pending:?}");
}

#[tokio::test]
async fn with_webhooks_off_nothing_is_kept_to_send_later() {
    let f = fixture_with(NSFW).await;
    let id = f
        .engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let task = f.storage.get_task(&id).await.unwrap().unwrap();
        if task.state == TaskState::Failed || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        f.storage.get_task(&id).await.unwrap().unwrap().state,
        TaskState::Failed
    );
    // The item's finish is recorded as handled (in the write that finished
    // it), so turning webhooks on later doesn't send events for tasks that
    // finished while they were off.
    let pending = f.storage.items_pending_webhook().await.unwrap();
    assert!(
        pending.is_empty(),
        "left pending with webhooks off: {pending:?}"
    );
}

/// A webhook receiver for the delivery tests: records events as [`Recorder`]
/// does, and of the finished ones holds the first for `hold_first` and
/// refuses the next `fail`.
#[derive(Default)]
struct Flaky {
    recorder: Recorder,
    hold_first: Duration,
    fail: std::sync::atomic::AtomicUsize,
    /// Finished events it was sent.
    attempts: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl crate::WebhookSink for Flaky {
    async fn deliver(&self, event: &crate::TaskEvent) -> Result<(), crate::WebhookError> {
        use std::sync::atomic::Ordering;
        if event.kind != crate::EventKind::Finished {
            return self.recorder.deliver(event).await;
        }
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            tokio::time::sleep(self.hold_first).await;
        }
        if self
            .fail
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(crate::WebhookError("refused".into()));
        }
        self.recorder.deliver(event).await
    }

    fn target(&self) -> String {
        "test://recorder".into()
    }
}

impl Flaky {
    fn attempts(&self) -> usize {
        self.attempts.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// An engine on SQLite with webhook `sink`, and `toml` besides the nsfw model.
async fn engine_with_sink(
    toml: &str, sink: Arc<dyn crate::WebhookSink>,
) -> (Engine, Arc<dyn Storage>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &format!("{toml}{NSFW}"));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), Some(sink));
    (engine, storage, dir)
}

/// Wait until `id`'s item has finished, and its finished webhook is no longer
/// pending.
async fn wait_delivered(storage: &Arc<dyn Storage>, id: &str, limit: Duration) {
    let deadline = Instant::now() + limit;
    loop {
        let task = storage.get_task(id).await.unwrap().unwrap();
        let pending = storage.items_pending_webhook().await.unwrap();
        if crate::aggregate::item_terminal(task.items[0].state)
            && !pending.iter().any(|p| p.task_id == id)
        {
            return;
        }
        assert!(Instant::now() < deadline, "still pending: {pending:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn redelivery_skips_an_item_being_delivered_here() {
    let sink = Arc::new(Flaky {
        hold_first: Duration::from_millis(2500),
        ..Default::default()
    });
    let webhook = "[webhook]\nurl = \"http://127.0.0.1:1\"\nredelivery_secs = 1\n";
    let (engine, storage, _dir) = engine_with_sink(webhook, sink.clone()).await;
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    // The first delivery takes 2.5 s, through two rounds of redelivery.
    wait_delivered(&storage, &id, Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(sink.recorder.finished(&id), [TaskState::Failed]);
    assert_eq!(sink.attempts(), 1, "delivered again while being delivered");
}

#[tokio::test]
async fn a_restart_delivers_what_the_last_process_had_claimed() {
    let sink = Arc::new(Recorder::default());
    let (engine, storage, _dir) = engine_with_sink("", sink.clone()).await;
    // Finished by the last process, which was delivering its webhook (for an
    // hour yet) when it stopped.
    storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let claim = apollo_storage::Delivery::Claim {
        holder: "old/proc",
        target: "test://recorder",
        ttl: Duration::from_secs(3600),
    };
    assert!(
        storage
            .set_item_state("t", 0, ItemState::Completed, None, Fence::Unchecked, claim)
            .await
            .unwrap()
    );
    assert!(
        storage
            .set_task_state("t", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap()
    );

    // One process per SQLite database: its start sends it at once.
    engine.recover().await.unwrap();
    wait_delivered(&storage, "t", Duration::from_secs(5)).await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test]
async fn a_failed_delivery_hands_its_claim_back() {
    let sink = Arc::new(Flaky {
        fail: 3.into(),
        ..Default::default()
    });
    let (engine, storage, _dir) = engine_with_sink("", sink.clone()).await;
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    // Three attempts, over about 4 s, then the claim is handed back: anyone
    // may take it.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let taken = storage
            .claim_pending_webhooks(
                "other/proc",
                None,
                apollo_storage::ClaimMode::Open,
                Duration::from_secs(60),
                100,
            )
            .await
            .unwrap();
        if taken.iter().any(|p| p.task_id == id) {
            break;
        }
        assert!(Instant::now() < deadline, "the claim wasn't handed back");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sink.attempts(), 3);
    assert!(sink.recorder.finished(&id).is_empty());
}

#[tokio::test]
async fn turning_webhooks_off_settles_this_instances_deliveries() {
    let sink = Arc::new(Flaky {
        fail: 1.into(),
        ..Default::default()
    });
    let (engine, storage, dir) = engine_with_sink("", sink.clone()).await;
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    // The first attempt fails; before the next, webhooks are turned off.
    let deadline = Instant::now() + Duration::from_secs(5);
    while sink.attempts() == 0 {
        assert!(Instant::now() < deadline, "never delivered");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    engine.reload(config_in(&dir, NSFW), None).await.unwrap();
    // The next attempt finds them off, and marks the item: nothing is kept.
    wait_delivered(&storage, &id, Duration::from_secs(5)).await;
    assert_eq!(sink.attempts(), 1);
}

#[tokio::test]
async fn a_rollup_that_fails_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, NSFW);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    // Twice: the rollup as the item finishes, and the one after the task's
    // run. With no webhook, only trying again finishes the task.
    let failing = crate::testing::FailFinish::new(storage.clone(), 2);
    let engine = Engine::new(Arc::new(config), Arc::new(failing), None);
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let state = storage.get_task(&id).await.unwrap().unwrap().state;
        if state == TaskState::Failed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the task stayed {state:?} after its rollups failed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// An engine with one slot and a one-second lease, on SQLite behind a
/// [`Stalled`](crate::testing::Stalled) store. With `shared`, the store says
/// it is shared, so the engine renews its leases as on SurrealDB.
async fn stalled_engine(
    shared: bool,
) -> (
    Engine,
    Arc<dyn Storage>,
    crate::testing::StallGate,
    tempfile::TempDir,
) {
    stalled_engine_with(shared, 1).await
}

/// [`stalled_engine`], with a lease of `lease_secs`.
async fn stalled_engine_with(
    shared: bool, lease_secs: u32,
) -> (
    Engine,
    Arc<dyn Storage>,
    crate::testing::StallGate,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config_in(&dir, &format!("[app]\nmax_concurrent = 1\n{NSFW}"));
    config.database.lease_secs = lease_secs;
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (stalled, gate) = if shared {
        crate::testing::Stalled::new_shared(sqlite.clone())
    } else {
        crate::testing::Stalled::new(sqlite.clone())
    };
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), None);
    (engine, sqlite, gate, dir)
}

fn in_flight(engine: &Engine) -> usize {
    engine
        .inner
        .in_flight
        .load(std::sync::atomic::Ordering::SeqCst)
}

/// Whether the run of `id` has lost its claim; `None` when there is none.
fn run_lost(engine: &Engine, id: &str) -> Option<bool> {
    engine.inner.runs.lock().unwrap().get(id).map(|r| r.lost())
}

/// Whether `done` turned true within `limit`.
async fn wait_within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

#[tokio::test]
async fn a_run_without_confirmed_renewals_stops_within_its_lease() {
    let (engine, sqlite, gate, _dir) = stalled_engine(true).await;
    // The only slot is taken, so the item waits for it.
    let slot = engine.inner.gate.clone().acquire(0).await;
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    assert!(wait_within(Duration::from_secs(2), || in_flight(&engine) == 1).await);
    // Renewals that answer keep it going past its first lease.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(run_lost(&engine, &id), Some(false));

    // The database stops answering: the run goes on for a while, then stops
    // before its lease can lapse.
    gate.shut();
    let shut = Instant::now();
    let stopped = wait_within(Duration::from_secs(2), || {
        in_flight(&engine) == 0 && engine.inner.runs.lock().unwrap().is_empty()
    })
    .await;
    let took = shut.elapsed();
    assert!(stopped, "the run never stopped");
    assert!(
        took >= Duration::from_millis(400) && took < Duration::from_secs(1),
        "stopped {took:?} after the database went away"
    );
    // It wrote nothing: the item wasn't cancelled.
    let stored = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(
        (stored.state, stored.items[0].state),
        (TaskState::Processing, ItemState::Queued)
    );
    // Its claim comes back once the database answers, not before.
    let grace = Duration::from_secs(10);
    let open = || async {
        sqlite
            .claimable_tasks(
                apollo_storage::ClaimMode::Open,
                engine.node(),
                &[],
                grace,
                None,
                10,
            )
            .await
            .unwrap()
            .iter()
            .any(|c| c.id == id)
    };
    assert!(!open().await, "handed back while the database was away");
    gate.open();
    let deadline = Instant::now() + Duration::from_secs(1);
    while !(open().await && engine.inner.unreleased.lock().unwrap().is_empty()) {
        assert!(Instant::now() < deadline, "the claim wasn't handed back");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Handed back: the next claim counts no attempt.
    let next = apollo_storage::Lease {
        token: "next",
        node: engine.node(),
        process: "p",
        ttl: Duration::from_secs(60),
    };
    assert_eq!(
        sqlite
            .claim_task(&id, &next, apollo_storage::ClaimMode::Open, grace)
            .await
            .unwrap(),
        Some(0)
    );
    drop(slot);
}

#[tokio::test]
async fn renewals_that_answer_keep_a_run_going() {
    let (engine, sqlite, _gate, _dir) = stalled_engine(true).await;
    let slot = engine.inner.gate.clone().acquire(0).await;
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    // Three leases on, renewals still confirm the claim.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(run_lost(&engine, &id), Some(false));
    assert_eq!(in_flight(&engine), 1);

    // With the slot, the item runs to its end, as without leases.
    drop(slot);
    assert!(
        wait_within(Duration::from_secs(5), || {
            in_flight(&engine) == 0 && engine.inner.runs.lock().unwrap().is_empty()
        })
        .await
    );
    let stored = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Failed, "local files are refused");
    let pending = sqlite.items_pending_webhook().await.unwrap();
    assert!(
        pending.iter().all(|p| p.task_id != id),
        "its finished webhook is left pending: {pending:?}"
    );
}

#[tokio::test]
async fn sqlite_runs_have_no_renewal_limit() {
    let (engine, sqlite, gate, _dir) = stalled_engine(false).await;
    let slot = engine.inner.gate.clone().acquire(0).await;
    let id = engine
        .submit(local_file_submission(), None)
        .await
        .unwrap()
        .id;
    // Nothing renews a lease on SQLite, so an outage stops nothing.
    gate.shut();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(run_lost(&engine, &id), Some(false));

    gate.open();
    drop(slot);
    assert!(
        wait_within(Duration::from_secs(5), || {
            in_flight(&engine) == 0 && engine.inner.runs.lock().unwrap().is_empty()
        })
        .await
    );
    let stored = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Failed);
}

#[tokio::test]
async fn deadlines_come_five_sixths_into_the_lease() {
    let ms = Duration::from_millis;
    let ns = Duration::from_nanos;
    for (lease_secs, period, limit) in [
        (30, ms(10_000), ms(25_000)),
        (1, ns(333_333_333), ns(833_333_333)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(&dir, "");
        config.database.lease_secs = lease_secs;
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), storage, None);
        let ttl = Duration::from_secs(lease_secs.into());
        assert_eq!(engine.unconfirmed_limit(), limit);
        // No run: a renewal period.
        assert_eq!(engine.next_deadline(), period);

        // The earliest deadline among the runs going.
        let fresh = engine.register("1", "t".into(), Instant::now()).unwrap();
        let left = engine.next_deadline();
        assert!(
            left <= limit && left > limit * 9 / 10,
            "{left:?} of {ttl:?}"
        );
        let late = engine
            .register("2", "t".into(), Instant::now() - ttl * 17 / 30)
            .unwrap();
        let left = engine.next_deadline();
        assert!(
            left <= ttl * 8 / 30 && left > ttl * 7 / 30,
            "{left:?} of {ttl:?}"
        );
        // Past it: due now.
        let lapsed = engine
            .register("3", "t".into(), Instant::now() - ttl * 4 / 3)
            .unwrap();
        assert_eq!(engine.next_deadline(), Duration::ZERO);
        // A confirmation moves a deadline on, never back.
        lapsed.ctl.confirm(Instant::now());
        late.ctl.confirm(Instant::now());
        assert!(engine.next_deadline() > limit * 9 / 10);
        lapsed.ctl.confirm(Instant::now() - ttl);
        assert!(engine.next_deadline() > limit * 9 / 10);
        drop((fresh, late, lapsed));
    }
}

#[tokio::test]
async fn a_run_claimed_late_stops_at_its_deadline() {
    // A one-second lease: the deadline is 5/6 of a second after the claim.
    let (engine, _sqlite, gate, _dir) = stalled_engine(true).await;
    gate.shut();
    // Its claim's write was slow: sent 700 ms ago.
    let run = engine
        .register(
            "slow",
            "t".into(),
            Instant::now() - Duration::from_millis(700),
        )
        .unwrap();
    let start = Instant::now();
    assert!(wait_within(Duration::from_millis(400), || run.ctl.lost()).await);
    let took = start.elapsed();
    // About 133 ms on: at its deadline, not a renewal (and its limit) later.
    assert!(
        took >= Duration::from_millis(100) && took < Duration::from_millis(300),
        "stopped {took:?} after registering"
    );
    assert!(
        engine
            .inner
            .unreleased
            .lock()
            .unwrap()
            .iter()
            .any(|h| h.task_id == "slow"),
        "kept to hand back"
    );
    gate.open();
}

/// A `pdq` model `hash` whose block list (in `dir`) lists `ab…ab` as
/// category `id`, with categories 1 = known and 2 = other; matching any image.
fn pdq_config(dir: &std::path::Path, id: u32) -> String {
    let list = dir.join("list.txt");
    std::fs::write(&list, format!("{} {id}\n", "ab".repeat(32))).unwrap();
    format!(
        "[cache]\n[models.hash]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = 256\nmin_quality = 0\n",
        list.display()
    )
}

/// A 64×64 binary PPM image, its pixels varied by `seed`.
fn ppm(seed: u8) -> Vec<u8> {
    let mut bytes = b"P6\n64 64\n255\n".to_vec();
    for y in 0..64u32 {
        for x in 0..64u32 {
            bytes.extend([
                (x * 4) as u8 ^ seed,
                (y * 4) as u8,
                ((x + y) * 2) as u8 ^ seed,
            ]);
        }
    }
    bytes
}

/// Classify `input` with `hash`, and the category names it answered.
async fn classify_hash(engine: &Engine, storage: &Arc<dyn Storage>, input: Input) -> Vec<String> {
    classify_hash_output(engine, storage, input)
        .await
        .predictions
        .iter()
        .map(|p| p.name.clone())
        .collect()
}

/// Classify `input` with `hash`, and its classification.
async fn classify_hash_output(
    engine: &Engine, storage: &Arc<dyn Storage>, input: Input,
) -> apollo_domain::Classification {
    let submission = Submission {
        input,
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let deadline = Instant::now() + Duration::from_secs(10);
    let task = loop {
        let task = storage.get_task(&id).await.unwrap().unwrap();
        if crate::aggregate::task_terminal(task.state) {
            break task;
        }
        assert!(Instant::now() < deadline, "{id} didn't finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    match &task.items[0].results["hash"].output {
        Some(apollo_domain::ModelOutput::Classification(c)) => c.clone(),
        other => panic!("no classification: {other:?} in {task:?}"),
    }
}

/// An upload of `bytes`, staged for `engine`.
fn upload(engine: &Engine, bytes: &[u8]) -> Input {
    let path = engine
        .ensure_upload_dir()
        .unwrap()
        .join(format!("{}.bin", uuid::Uuid::new_v4()));
    std::fs::write(&path, bytes).unwrap();
    Input::Bytes {
        path,
        kind: MediaKind::Image,
    }
}

fn cache_hits(engine: &Engine) -> u64 {
    engine
        .inner
        .metrics
        .cache_hits
        .load(std::sync::atomic::Ordering::Relaxed)
}

#[tokio::test]
async fn a_restart_with_the_same_config_hits_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let image = ppm(7);
    {
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config.clone()), storage.clone(), None);
        let input = upload(&engine, &image);
        assert_eq!(classify_hash(&engine, &storage, input).await, ["known"]);
        assert_eq!(cache_hits(&engine), 0);
    }
    // The next process, with the same config: the key is the same.
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let input = upload(&engine, &image);
    assert_eq!(classify_hash(&engine, &storage, input).await, ["known"]);
    assert_eq!(cache_hits(&engine), 1);
}

#[tokio::test]
async fn emitted_hashes_come_back_fresh_and_from_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let toml = format!("{}emit_hashes = true\n", pdq_config(dir.path(), 1));
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let image = ppm(7);
    let (hash, quality) =
        apollo_inference::pdq_hash(&apollo_media::decode_image(&image, None).unwrap());
    let want = [apollo_domain::PerceptualHash {
        hash: hash.to_string(),
        quality,
        at: 0.0,
    }];

    let fresh = classify_hash_output(&engine, &storage, upload(&engine, &image)).await;
    assert_eq!(cache_hits(&engine), 0);
    assert_eq!(fresh.hashes, want);
    let cached = classify_hash_output(&engine, &storage, upload(&engine, &image)).await;
    assert_eq!(cache_hits(&engine), 1);
    assert_eq!(cached, fresh);

    // Without `emit_hashes`, another key and no hashes.
    engine
        .reload(config_in(&dir, &pdq_config(dir.path(), 1)), None)
        .await
        .unwrap();
    let plain = classify_hash_output(&engine, &storage, upload(&engine, &image)).await;
    assert_eq!(cache_hits(&engine), 1);
    assert!(plain.hashes.is_empty());
    assert_eq!(plain.predictions, fresh.predictions);
}

#[tokio::test]
async fn a_reload_that_changes_a_list_misses_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let toml = pdq_config(dir.path(), 1);
    let storage;
    let engine = {
        let config = config_in(&dir, &toml);
        storage = apollo_storage::open(&config.database).await.unwrap();
        Engine::new(Arc::new(config), storage.clone(), None)
    };
    let image = ppm(7);
    assert_eq!(
        classify_hash(&engine, &storage, upload(&engine, &image)).await,
        ["known"]
    );

    // The same config text, the list rewritten: a new key, so the image is
    // classified again, by the new list.
    let toml_other = pdq_config(dir.path(), 2);
    assert_eq!(toml_other, toml, "only the list's contents changed");
    engine.reload(config_in(&dir, &toml), None).await.unwrap();
    assert_eq!(
        classify_hash(&engine, &storage, upload(&engine, &image)).await,
        ["other"]
    );
    assert_eq!(cache_hits(&engine), 0);

    // Scheduling settings keep the key.
    let scheduling = toml.replace(
        "min_quality = 0\n",
        "min_quality = 0\ntimeout = 7\npriority = 3\nmax_pending = 9\nmax_concurrent = 2\n",
    );
    engine
        .reload(config_in(&dir, &scheduling), None)
        .await
        .unwrap();
    assert_eq!(
        classify_hash(&engine, &storage, upload(&engine, &image)).await,
        ["other"]
    );
    assert_eq!(cache_hits(&engine), 1);
}

#[tokio::test]
async fn a_task_reports_its_inputs_blake3_without_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let toml = pdq_config(dir.path(), 1).replace("[cache]\n", "");
    let config = config_in(&dir, &toml);
    assert!(config.cache.is_none());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let image = ppm(7);
    let submission = Submission {
        input: upload(&engine, &image),
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let deadline = Instant::now() + Duration::from_secs(10);
    let task = loop {
        let task = storage.get_task(&id).await.unwrap().unwrap();
        if crate::aggregate::task_terminal(task.state) {
            break task;
        }
        assert!(Instant::now() < deadline, "{id} didn't finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(
        task.items[0].content_hash.as_deref(),
        Some(blake3_hex(&image).as_str())
    );
}

#[tokio::test]
async fn an_upload_hashed_by_its_caller_is_not_hashed_again() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let image = ppm(7);
    // Not the image's hash, so a worker that hashed the file again would
    // replace it.
    let given = blake3_hex(b"hashed while staged");
    let submission = Submission {
        input: upload(&engine, &image),
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: Some(given.clone()),
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    // Stored with the task.
    let task = storage.get_task(&id).await.unwrap().unwrap();
    assert_eq!(task.items[0].content_hash.as_deref(), Some(given.as_str()));
    let deadline = Instant::now() + Duration::from_secs(10);
    let task = loop {
        let task = storage.get_task(&id).await.unwrap().unwrap();
        if crate::aggregate::task_terminal(task.state) {
            break task;
        }
        assert!(Instant::now() < deadline, "{id} didn't finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(task.items[0].content_hash.as_deref(), Some(given.as_str()));

    // A URL's content is only known once fetched: a hash given with it is
    // not stored.
    let submission = Submission {
        input: Input::Image(apollo_domain::Url {
            main: "file:///nonexistent/apollo-test.png".into(),
            fallback: None,
        }),
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: Some(given),
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let task = storage.get_task(&id).await.unwrap().unwrap();
    assert_eq!(task.items[0].content_hash, None);
}

#[tokio::test]
async fn local_paths_skip_the_url_cache() {
    let dir = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let toml = format!(
        "[limits]\nallow_local_files = true\nlocal_roots = [\"{}\"]\n{}",
        files.path().display(),
        pdq_config(dir.path(), 1)
    );
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let path = files.path().join("a.ppm");
    let url = format!("file://{}", path.display());
    let input = || {
        Input::Image(apollo_domain::Url {
            main: url.clone(),
            fallback: None,
        })
    };

    std::fs::write(&path, ppm(7)).unwrap();
    assert_eq!(classify_hash(&engine, &storage, input()).await, ["known"]);
    let key = engine.cache_key("hash").unwrap();
    let url_hash = blake3_hex(url.as_bytes());
    assert_eq!(
        storage
            .url_cache_lookup(&url_hash, "hash", &key, 0)
            .await
            .unwrap(),
        None,
        "a local path's hint was recorded"
    );
    // The file at that path rewritten: read again, not taken for the old one.
    std::fs::write(&path, ppm(99)).unwrap();
    assert_eq!(classify_hash(&engine, &storage, input()).await, ["known"]);
    assert_eq!(cache_hits(&engine), 0);
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[tokio::test]
async fn an_image_and_a_video_of_the_same_bytes_are_cached_apart() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage, None);
    let url = |main: &str| apollo_domain::Url {
        main: main.into(),
        fallback: None,
    };
    let image = engine.item_cache_key("hash", Some(&Input::Image(url("http://h/a.gif"))));
    let video = engine.item_cache_key("hash", Some(&Input::Video(url("http://h/a.gif"))));
    let plain = engine.cache_key("hash").map(|k| k.to_string());
    assert_eq!(image, plain, "an image: the model's key");
    assert_ne!(video, image, "a video: a key of its own");
    assert_eq!(
        engine.item_cache_key("hash", None),
        plain,
        "text read from either"
    );
}

#[tokio::test]
async fn a_stopping_engine_takes_no_deliveries() {
    let sink = Arc::new(Recorder::default());
    let (engine, storage, _dir) = engine_with_sink("", sink.clone()).await;
    storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        storage
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED
            )
            .await
            .unwrap()
    );
    engine.shutdown().await;
    engine.redeliver_pending().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(sink.finished("t").is_empty());
    let pending = storage.items_pending_webhook().await.unwrap();
    assert_eq!(pending.len(), 1, "left pending: {pending:?}");
}

#[tokio::test]
async fn a_restart_sends_every_pending_event() {
    // More than a shared database's batch: SQLite sends them all at once.
    let sink = Arc::new(Recorder::default());
    let (engine, storage, _dir) = engine_with_sink("", sink.clone()).await;
    let n = 600;
    for i in 0..n {
        let id = format!("t{i}");
        storage
            .create_task(
                &task(&id, TaskState::Processing, ItemState::Processing, None),
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            storage
                .set_item_state(
                    &id,
                    0,
                    ItemState::Completed,
                    None,
                    Fence::Unchecked,
                    PLANTED
                )
                .await
                .unwrap()
        );
    }
    engine.recover().await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !storage.items_pending_webhook().await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "still pending after the restart");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sink.finished("t0").len(), 1);
}

#[tokio::test]
async fn a_drain_during_startup_never_serves() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, NSFW);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    // A task a crash left, which a start takes over.
    storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            Some(&crashed_claim()),
            None,
        )
        .await
        .unwrap();
    let lifecycle = crate::Lifecycle::new();
    lifecycle.starting(crate::Step::RecoveringTasks);
    let engine = Engine::with_lifecycle(
        Arc::new(config),
        storage.clone(),
        None,
        "n".into(),
        lifecycle.clone(),
    );
    assert!(!engine.lifecycle().ready());

    // The stop comes while it recovers: it takes nothing over, and the
    // steps that end afterwards don't make it ready.
    assert!(lifecycle.drain());
    assert_eq!(engine.recover().await.unwrap(), 0);
    lifecycle.starting(crate::Step::LoadingModels);
    engine.preloads_attempted().await;
    lifecycle.serving();
    assert_eq!(engine.lifecycle().phase(), crate::Phase::Draining);
    assert!(!engine.lifecycle().ready());

    // Left as the crash left it: the next taker counts its attempt.
    let next = apollo_storage::Lease {
        token: "next",
        ..crashed_claim()
    };
    assert_eq!(
        storage
            .claim_task("t", &next, apollo_storage::ClaimMode::Force, Duration::ZERO)
            .await
            .unwrap(),
        Some(1)
    );
}

#[tokio::test]
async fn a_draining_engine_starts_no_takeover_pass() {
    let (engine, sqlite, _gate, _dir) = stalled_engine(true).await;
    // A task nobody holds, which this instance could run.
    let mut queued = task("q", TaskState::Queued, ItemState::Queued, None);
    queued.items[0].models = vec!["nsfw".into()];
    queued.items[0].input = local_file_submission().input;
    sqlite.create_task(&queued, None, None).await.unwrap();

    assert!(engine.lifecycle().drain());
    assert_eq!(
        engine
            .take_over(crate::lease::Scope::All, None)
            .await
            .unwrap(),
        0
    );
    // Nor does the takeover loop take it, a few of its ticks on.
    engine.spawn_takeover();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(engine.inner.runs.lock().unwrap().is_empty());
    let open = sqlite
        .claimable_tasks(
            apollo_storage::ClaimMode::Open,
            "other",
            &[],
            Duration::from_secs(10),
            None,
            10,
        )
        .await
        .unwrap();
    assert!(open.iter().any(|c| c.id == "q"), "still nobody's: {open:?}");
    let stored = sqlite.get_task("q").await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Queued);
    // One that isn't draining takes it.
    let (store, _gate) = crate::testing::Stalled::new_shared(sqlite.clone());
    let other = Engine::new(engine.config(), Arc::new(store), None);
    assert_eq!(
        other
            .take_over(crate::lease::Scope::All, None)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn a_takeover_pass_in_progress_yields_to_a_drain() {
    // A drain for a stop, then one by hand (`apollo drain`), then a
    // hand-back alone, as an embedder whose engine never drains stops it.
    for how in ["drain", "by hand", "hand-back"] {
        // A two-second lease: a read slower than 2/3 s sends a pass to wait
        // a second before it looks again.
        let (engine, _sqlite, gate, _dir) = stalled_engine_with(true, 2).await;
        // Settled: in touch with the database for a whole lease.
        tokio::time::sleep(Duration::from_millis(2100)).await;
        assert!(engine.settled());
        gate.shut();
        let pass = tokio::spawn({
            let engine = engine.clone();
            async move { engine.take_over(crate::lease::Scope::All, None).await }
        });
        tokio::time::sleep(Duration::from_millis(800)).await;
        gate.open();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!pass.is_finished(), "waiting to look again");

        // The drain (or the hand-back) ends the wait, and the pass with it,
        // so the hand-back finds the pass lock free.
        match how {
            "drain" => assert!(engine.lifecycle().drain()),
            "by hand" => assert!(engine.lifecycle().set_drained(true)),
            _ => assert!(
                engine.shutdown_within(Duration::from_millis(200)).await,
                "the hand-back waited for the pass"
            ),
        }
        let taken = tokio::time::timeout(Duration::from_millis(400), pass)
            .await
            .expect("the pass ends at the drain")
            .unwrap()
            .unwrap();
        assert_eq!(taken, 0, "{how}");
        assert!(engine.shutdown_within(Duration::from_millis(200)).await);
    }
}

#[tokio::test]
async fn a_drained_engine_takes_nothing_over_until_undrained() {
    let (engine, sqlite, _gate, _dir) = stalled_engine(true).await;
    // A task nobody holds, which this instance could run.
    let mut queued = task("q", TaskState::Queued, ItemState::Queued, None);
    queued.items[0].models = vec!["nsfw".into()];
    queued.items[0].input = local_file_submission().input;
    sqlite.create_task(&queued, None, None).await.unwrap();

    assert!(engine.lifecycle().set_drained(true));
    assert_eq!(
        engine
            .take_over(crate::lease::Scope::All, None)
            .await
            .unwrap(),
        0
    );
    // Nor does the takeover loop take it, a few of its ticks on.
    engine.spawn_takeover();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(engine.inner.runs.lock().unwrap().is_empty());
    let stored = sqlite.get_task("q").await.unwrap().unwrap();
    assert_eq!(stored.state, TaskState::Queued);

    // Undrained, the loop takes it at a following tick.
    assert!(engine.lifecycle().set_drained(false));
    let deadline = Instant::now() + Duration::from_secs(3);
    while sqlite.get_task("q").await.unwrap().unwrap().state == TaskState::Queued
        && engine.inner.runs.lock().unwrap().is_empty()
    {
        assert!(Instant::now() < deadline, "not taken after the undrain");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_drained_engine_redelivers_no_webhooks_until_undrained() {
    let sink = Arc::new(Recorder::default());
    let (engine, sqlite, _dir) = engine_with_sink("", sink.clone()).await;
    // A finished item whose webhook is still to send.
    sqlite
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        sqlite
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED
            )
            .await
            .unwrap()
    );

    assert!(engine.lifecycle().set_drained(true));
    assert!(!engine.redeliver_pending().await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(sink.finished("t").is_empty());
    assert_eq!(sqlite.items_pending_webhook().await.unwrap().len(), 1);

    // Undrained, the next pass sends it.
    assert!(engine.lifecycle().set_drained(false));
    engine.redeliver_pending().await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sqlite.items_pending_webhook().await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "still pending after the undrain");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sink.finished("t").len(), 1);
}

#[tokio::test]
async fn a_draining_engine_redelivers_no_webhooks() {
    let sink = Arc::new(Recorder::default());
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, NSFW);
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (stalled, gate) = crate::testing::Stalled::new(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink.clone()));
    // A finished item whose webhook is still to send.
    sqlite
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        sqlite
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED
            )
            .await
            .unwrap()
    );

    // A pass claiming deliveries as the drain begins gives them back.
    gate.shut();
    let pass = tokio::spawn({
        let engine = engine.clone();
        async move { engine.redeliver_pending().await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(engine.lifecycle().drain());
    gate.open();
    assert!(!pass.await.unwrap());
    // And later passes claim nothing.
    assert!(!engine.redeliver_pending().await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(sink.finished("t").is_empty());

    // Still to send, and nobody's: another instance may send it.
    let open = sqlite
        .claim_pending_webhooks(
            "other/p",
            None,
            apollo_storage::ClaimMode::Open,
            Duration::from_secs(60),
            10,
        )
        .await
        .unwrap();
    assert_eq!(open.len(), 1, "{open:?}");
}

/// Whether `text` has a sample or the `# TYPE` line of family `name`.
fn has_family(text: &str, name: &str) -> bool {
    text.lines().any(|l| {
        l.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('{'))
            || l.starts_with(&format!("# TYPE {name} "))
    })
}

#[tokio::test]
async fn metrics_answer_while_the_database_hangs() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, NSFW);
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (stalled, gate) = crate::testing::Stalled::new(sqlite);
    let sink = Arc::new(Recorder::default());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink));

    gate.shut();
    let at = Instant::now();
    let text = engine.metrics_within(Duration::from_millis(300)).await;
    assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
    assert!(
        text.lines().any(|l| l == "apollo_metrics_database_ok 0"),
        "{text}"
    );
    for name in ["apollo_tasks", "apollo_webhooks_pending"] {
        assert!(!has_family(&text, name), "{name} in\n{text}");
    }
    // The rest needs no database.
    for line in ["apollo_ready 1", "apollo_model_loaded{model=\"nsfw\"} 0"] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    assert_eq!(
        engine.status_within(Duration::from_millis(50)).await.stored,
        None
    );

    // Once it answers, so do the counts.
    gate.open();
    let text = engine.metrics_text().await;
    for line in [
        "apollo_metrics_database_ok 1",
        "apollo_tasks{state=\"queued\"} 0",
        "apollo_webhooks_pending 0",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
}

#[tokio::test]
async fn status_waits_for_the_database_at_most_5_s() {
    for (timeout, limit) in [(30, 5), (0, 5), (5, 5), (1, 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(&dir, NSFW);
        config.database.timeout = timeout;
        let sqlite = apollo_storage::open(&config.database).await.unwrap();
        let (stalled, gate) = crate::testing::Stalled::new(sqlite);
        // With a webhook, so both counts are read.
        let sink = Arc::new(Recorder::default());
        let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink));
        let limit = Duration::from_secs(limit);
        let waited = |at: tokio::time::Instant| {
            let waited = at.elapsed();
            assert!(
                waited >= limit && waited < limit + Duration::from_millis(100),
                "[database].timeout = {timeout}: waited {waited:?}"
            );
        };

        // The database hangs: on a paused clock, each wait ends at the limit.
        gate.shut();
        tokio::time::pause();
        let at = tokio::time::Instant::now();
        assert_eq!(engine.status().await.stored, None);
        waited(at);
        let at = tokio::time::Instant::now();
        let text = engine.metrics_text().await;
        waited(at);
        assert!(
            text.lines().any(|l| l == "apollo_metrics_database_ok 0"),
            "{text}"
        );
        tokio::time::resume();
        gate.open();
    }
}

#[tokio::test]
async fn tasks_submitted_while_draining_still_run() {
    // Draining for a stop, then drained by hand (`apollo drain`).
    for by_hand in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir, &pdq_config(dir.path(), 1));
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), storage.clone(), None);
        if by_hand {
            assert!(engine.lifecycle().set_drained(true));
        } else {
            assert!(engine.lifecycle().drain());
        }
        // Meanwhile the instance serves what it is still sent.
        let input = upload(&engine, &ppm(7));
        assert_eq!(classify_hash(&engine, &storage, input).await, ["known"]);
    }
}

#[tokio::test]
async fn wait_for_returns_early_once_stopping() {
    let f = fixture().await;
    f.storage
        .create_task(
            &task("w", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let waiting = tokio::spawn({
        let engine = f.engine.clone();
        async move { engine.wait_for("w", Duration::from_secs(30)).await }
    });
    // The drain delay leaves it waiting; the stop ends it, with the task as
    // it is.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.engine.lifecycle().drain());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiting.is_finished());
    f.engine.lifecycle().stopping();
    let now = tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("the wait ends at the stop")
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(now.state, TaskState::Processing);

    // One that starts while stopping returns at once.
    let started = Instant::now();
    let now = f
        .engine
        .wait_for("w", Duration::from_secs(30))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(now.state, TaskState::Processing);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn a_task_watch_ends_shutting_down() {
    let f = fixture().await;
    f.engine
        .inner
        .storage
        .create_task(
            &task("w", TaskState::Queued, ItemState::Queued, None),
            None,
            None,
        )
        .await
        .unwrap();
    let mut watch = f.engine.watch("w");
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Queued
    );
    let next = tokio::spawn(async move { watch.next().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.engine.lifecycle().drain());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!next.is_finished(), "a drain doesn't end a watch");

    f.engine.lifecycle().stopping();
    let ended = tokio::time::timeout(Duration::from_secs(1), next)
        .await
        .expect("the watch ends at the stop")
        .unwrap();
    assert!(matches!(ended, Err(EngineError::ShuttingDown)), "{ended:?}");
    // One started while stopping ends at once.
    let mut late = f.engine.watch("w");
    let ended = late.next().await;
    assert!(matches!(ended, Err(EngineError::ShuttingDown)), "{ended:?}");
}

#[tokio::test]
async fn hand_back_on_a_stalled_store_gives_up_after_the_limit() {
    let (engine, sqlite, gate, _dir) = stalled_engine(true).await;
    let mine = apollo_storage::Lease {
        token: "mine",
        node: engine.node(),
        ..crashed_claim()
    };
    sqlite
        .create_task(
            &task("m", TaskState::Processing, ItemState::Processing, None),
            Some(&mine),
            None,
        )
        .await
        .unwrap();
    let _run = engine.register("m", "mine".into(), Instant::now()).unwrap();

    // The database stops answering as the instance stops.
    gate.shut();
    let started = Instant::now();
    assert!(!engine.shutdown_within(Duration::from_millis(300)).await);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_secs(1),
        "gave up after {took:?}"
    );

    // Not handed back: taking it over counts an attempt.
    gate.open();
    let later = apollo_storage::Lease {
        token: "later",
        ..crashed_claim()
    };
    assert_eq!(
        sqlite
            .claim_task(
                "m",
                &later,
                apollo_storage::ClaimMode::Force,
                Duration::ZERO
            )
            .await
            .unwrap(),
        Some(1)
    );
}

#[tokio::test]
async fn a_failed_preload_counts_as_attempted() {
    let dir = tempfile::tempdir().unwrap();
    let pinned = |name: &str| {
        let list = dir.path().join(format!("{name}.txt"));
        std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
        let toml = format!(
            "[models.{name}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
             categories = {{ 1 = \"known\" }}\nkeep_in_memory = true\n",
            list.display()
        );
        (list, toml)
    };
    let (_, good) = pinned("good");
    let (list, gone) = pinned("gone");
    let config = config_in(&dir, &format!("{good}{gone}"));
    // Gone once the config is checked: that model's load fails.
    std::fs::remove_file(&list).unwrap();
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage, None);

    tokio::time::timeout(Duration::from_secs(10), engine.preloads_attempted())
        .await
        .expect("both pinned models tried to load");
    let loaded = |model: &str| engine.live().registry.get(model).unwrap().snapshot().loaded;
    assert!(loaded("good"));
    assert!(!loaded("gone"));
}

#[tokio::test]
async fn resumed_items_past_the_limit_count_as_full_load() {
    use crate::load::Sampler;
    use crate::{Database, Preload};

    let dir = tempfile::tempdir().unwrap();
    let config = config_in(
        &dir,
        &format!("[app]\nmax_pending = 2\n{NSFW}max_pending = 4\n"),
    );
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), sqlite, None);
    let lc = engine.lifecycle();
    // The first sample is there at once: idle, on SQLite.
    let load = lc.load();
    assert!(load.sampled_at.is_some());
    assert_eq!(
        (load.utilization, load.free(), load.database),
        (0.0, Some(2), Database::NotShared)
    );
    assert!(lc.ready_strict());
    assert_eq!(lc.weight(), 100);

    // Resumed items take their place whatever the limit: 3 of 2.
    let nsfw = ["nsfw".to_string()];
    let held: Vec<_> = (0..3).map(|_| engine.reserve_resumed(&nsfw)).collect();
    let snapshot = Sampler::default().sample(engine.load_inputs(None), tokio::time::Instant::now());
    assert_eq!(
        (snapshot.utilization, snapshot.free(), snapshot.weight(true)),
        (1.0, Some(0), 1)
    );
    assert_eq!(snapshot.degraded(), ["load"]);
    let model = &snapshot.models[0];
    assert_eq!(
        (
            model.label.as_str(),
            model.preload,
            model.admitted,
            model.max_pending
        ),
        ("nsfw", Preload::Lazy, 3, 4)
    );

    // The engine's own sampler has it within a second.
    assert!(wait_within(Duration::from_secs(2), || lc.load().utilization == 1.0).await);
    let text = engine.metrics_text().await;
    for line in [
        "apollo_utilization 1",
        "apollo_lb_weight 1",
        "apollo_degraded{reason=\"load\"} 1",
        "apollo_model_utilization{model=\"nsfw\"} 0.75",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    drop(held);
}

#[tokio::test]
async fn a_reload_shows_in_the_load_sample() {
    let f = fixture_with(PIPELINE).await;
    let mut config = (*f.engine.config()).clone();
    config.app.port += 1;
    f.engine.reload(config, None).await.unwrap();
    let lc = f.engine.lifecycle();
    assert!(
        wait_within(Duration::from_secs(2), || lc.load().generation == 2).await,
        "{:?}",
        lc.load()
    );
    assert_eq!(lc.load().restart_required, ["app.port"]);
}

#[tokio::test]
async fn a_stop_during_recovery_hands_back_the_claim_it_was_making() {
    // The stop comes while the claim's answer is late (it landed), then
    // while the read after the claim waits.
    for hold_answer in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir, &format!("[app]\nmax_concurrent = 1\n{NSFW}"));
        let sqlite = apollo_storage::open(&config.database).await.unwrap();
        // A task a crash left, which the start takes over.
        let mut crashed = task("t", TaskState::Processing, ItemState::Processing, None);
        crashed.items[0].models = vec!["nsfw".into()];
        crashed.items[0].input = local_file_submission().input;
        sqlite
            .create_task(&crashed, Some(&crashed_claim()), None)
            .await
            .unwrap();
        let (stalled, gate) = crate::testing::Stalled::new(sqlite.clone());
        let lc = crate::Lifecycle::new();
        lc.starting(crate::Step::RecoveringTasks);
        let engine = Engine::with_lifecycle(
            Arc::new(config),
            Arc::new(stalled),
            None,
            "n".into(),
            lc.clone(),
        );
        // Its item waits for the only slot, so the task is unfinished at the
        // hand-back.
        let _slot = engine.inner.gate.clone().acquire(0).await;

        // Recovery as the start runs it: dropped once a stop is asked for.
        gate.shut_after("claim_task", hold_answer);
        let start = tokio::spawn({
            let (engine, lc) = (engine.clone(), lc.clone());
            async move {
                tokio::select! {
                    biased;
                    () = lc.reached(crate::Phase::Draining) => None,
                    resumed = engine.recover() => Some(resumed),
                }
            }
        });
        assert!(
            wait_within(Duration::from_secs(5), || gate.is_shut()).await,
            "never claimed"
        );
        assert!(lc.drain());
        assert!(start.await.unwrap().is_none(), "the stop ends the start");

        // The hand-back covers the claim recovery was making.
        lc.stopping();
        gate.open();
        assert!(engine.hand_back().await);
        let next = apollo_storage::Lease {
            token: "next",
            ..crashed_claim()
        };
        assert_eq!(
            sqlite
                .claim_task("t", &next, apollo_storage::ClaimMode::Force, Duration::ZERO)
                .await
                .unwrap(),
            Some(1),
            "only the crash counts an attempt (answer held: {hold_answer})"
        );
    }
}

#[tokio::test]
async fn a_drain_during_a_candidates_read_claims_nothing() {
    // A drain for a stop, then one by hand.
    for by_hand in [false, true] {
        let (engine, sqlite, gate, _dir) = stalled_engine(true).await;
        // A task nobody holds, which this instance could run.
        let mut queued = task("q", TaskState::Queued, ItemState::Queued, None);
        queued.items[0].models = vec!["nsfw".into()];
        queued.items[0].input = local_file_submission().input;
        sqlite.create_task(&queued, None, None).await.unwrap();

        // The pass finds it, and its read of the task hangs.
        gate.shut_after("claimable_tasks", false);
        let pass = tokio::spawn({
            let engine = engine.clone();
            async move { engine.take_over(crate::lease::Scope::All, None).await }
        });
        assert!(wait_within(Duration::from_secs(2), || gate.is_shut()).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!pass.is_finished());
        if by_hand {
            assert!(engine.lifecycle().set_drained(true));
        } else {
            assert!(engine.lifecycle().drain());
        }
        let taken = tokio::time::timeout(Duration::from_millis(400), pass)
            .await
            .expect("the pass ends at the drain")
            .unwrap()
            .unwrap();
        assert_eq!(taken, 0, "by hand: {by_hand}");

        // Nothing claimed, nothing run, and the hand-back is free to go.
        gate.open();
        assert!(engine.inner.runs.lock().unwrap().is_empty());
        let open = sqlite
            .claimable_tasks(
                apollo_storage::ClaimMode::Open,
                "other",
                &[],
                Duration::from_secs(10),
                None,
                10,
            )
            .await
            .unwrap();
        assert!(open.iter().any(|c| c.id == "q"), "claimed: {open:?}");
        assert!(engine.shutdown_within(Duration::from_millis(200)).await);
    }
}

#[tokio::test]
async fn a_drained_engine_takes_back_only_its_own_pinned_tasks() {
    let (engine, sqlite, _gate, _dir) = stalled_engine(true).await;
    // Handed back after a database hiccup while drained: an upload of this
    // node's, which nobody else can run. And a task any instance may run.
    let upload = staged_upload(&engine, "mine.bin");
    let mut mine = task(
        "mine",
        TaskState::Processing,
        ItemState::Processing,
        Some(upload),
    );
    mine.items[0].models = vec!["nsfw".into()];
    sqlite
        .create_task(&mine, None, Some(engine.node()))
        .await
        .unwrap();
    let mut open = task("open", TaskState::Queued, ItemState::Queued, None);
    open.items[0].models = vec!["nsfw".into()];
    open.items[0].input = local_file_submission().input;
    sqlite.create_task(&open, None, None).await.unwrap();
    // Their items wait for the only slot.
    let _slot = engine.inner.gate.clone().acquire(0).await;

    assert!(engine.lifecycle().set_drained(true));
    engine.spawn_takeover();
    assert!(
        wait_within(Duration::from_secs(3), || run_lost(&engine, "mine")
            == Some(false))
        .await,
        "its own upload wasn't taken back"
    );
    // A few ticks on, the other is still nobody's.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(run_lost(&engine, "open"), None);
    let others = sqlite
        .claimable_tasks(
            apollo_storage::ClaimMode::Open,
            "other",
            &[],
            Duration::from_secs(10),
            None,
            10,
        )
        .await
        .unwrap();
    assert!(
        others.iter().any(|c| c.id == "open"),
        "taken while drained: {others:?}"
    );
}

#[tokio::test]
async fn a_drained_engine_finds_its_own_pinned_task_behind_a_backlog() {
    let (engine, sqlite, _gate, _dir) = stalled_engine(true).await;
    // More tasks any instance may run than a pass reads pages of, all older
    // than this node's own upload.
    for i in 0..crate::lease::PAGE * crate::lease::PASS_PAGES {
        let open = task(
            &format!("a{i:03}"),
            TaskState::Queued,
            ItemState::Queued,
            None,
        );
        sqlite.create_task(&open, None, None).await.unwrap();
    }
    let upload = staged_upload(&engine, "mine.bin");
    let mut mine = task(
        "mine",
        TaskState::Processing,
        ItemState::Processing,
        Some(upload),
    );
    mine.items[0].models = vec!["nsfw".into()];
    sqlite
        .create_task(&mine, None, Some(engine.node()))
        .await
        .unwrap();
    let _slot = engine.inner.gate.clone().acquire(0).await;

    assert!(engine.lifecycle().set_drained(true));
    engine.spawn_takeover();
    assert!(
        wait_within(Duration::from_secs(3), || run_lost(&engine, "mine")
            == Some(false))
        .await,
        "its own upload wasn't found behind the backlog"
    );
    assert_eq!(
        engine.inner.runs.lock().unwrap().len(),
        1,
        "took more than its own"
    );
}

#[tokio::test]
async fn a_draining_engine_stays_in_touch_with_the_database() {
    let (engine, _sqlite, _gate, _dir) = stalled_engine(true).await;
    engine.spawn_takeover();
    let lc = engine.lifecycle();
    let in_touch = || matches!(lc.load().database, crate::Database::Ok { .. });
    // Idle, it has nothing else to ask the database, yet its contact stays
    // ok past two leases (1 s each) while it drains, and while it stops.
    assert!(lc.drain());
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(in_touch(), "{:?}", lc.load().database);
    lc.stopping();
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(in_touch(), "{:?}", lc.load().database);
}

/// An engine sharing its database (a one-second lease), with webhooks to
/// `sink` and no periodic redelivery, and a finished webhook whose delivery
/// a crash left claimed, now lapsed: only a settled instance takes it.
async fn crashed_delivery_engine(
    sink: Arc<Recorder>,
) -> (
    Engine,
    Arc<dyn Storage>,
    crate::testing::StallGate,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config_in(&dir, NSFW);
    config.database.lease_secs = 1;
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    sqlite
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            None,
            None,
        )
        .await
        .unwrap();
    let crashed = apollo_storage::Delivery::Claim {
        holder: "gone/proc",
        target: "test://recorder",
        ttl: Duration::from_millis(1),
    };
    assert!(
        sqlite
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                crashed
            )
            .await
            .unwrap()
    );
    assert!(
        sqlite
            .set_task_state("t", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap()
    );
    let (stalled, gate) = crate::testing::Stalled::new_shared(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink));
    (engine, sqlite, gate, dir)
}

/// Wait until no webhook is pending.
async fn wait_none_pending(storage: &Arc<dyn Storage>, limit: Duration) {
    let deadline = Instant::now() + limit;
    while !storage.items_pending_webhook().await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "still pending");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_drain_by_hand_in_the_first_lease_waits_to_send_a_crashs_webhooks() {
    let sink = Arc::new(Recorder::default());
    let (engine, sqlite, _gate, _dir) = crashed_delivery_engine(sink.clone()).await;
    // The start's first pass isn't settled, so it leaves the crash's claim;
    // drained right after it.
    engine.recover().await.unwrap();
    assert!(engine.lifecycle().set_drained(true));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(sink.finished("t").is_empty(), "sent while drained");
    assert_eq!(sqlite.items_pending_webhook().await.unwrap().len(), 1);

    // Undrained, the start's own loop sends it.
    assert!(engine.lifecycle().set_drained(false));
    wait_none_pending(&sqlite, Duration::from_secs(3)).await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test]
async fn a_drain_by_hand_during_the_settled_redelivery_waits_for_the_undrain() {
    let sink = Arc::new(Recorder::default());
    let (engine, sqlite, gate, _dir) = crashed_delivery_engine(sink.clone()).await;
    engine.recover().await.unwrap();
    // Once settled, the start's loop claims the delivery; the drain comes
    // before it hears back.
    gate.shut_after("claim_pending_webhooks", true);
    assert!(
        wait_within(Duration::from_secs(3), || gate.is_shut()).await,
        "no settled pass"
    );
    assert!(engine.lifecycle().set_drained(true));
    gate.open();
    // It hands the claim back and sends nothing...
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(sink.finished("t").is_empty(), "sent while drained");
    assert_eq!(sqlite.items_pending_webhook().await.unwrap().len(), 1);

    // ...until undrained.
    assert!(engine.lifecycle().set_drained(false));
    wait_none_pending(&sqlite, Duration::from_secs(3)).await;
    assert_eq!(sink.finished("t"), [TaskState::Completed]);
}

#[tokio::test]
async fn a_reload_that_settles_the_last_loading_pinned_model_ends_the_wait() {
    // The model still loading is unpinned, then removed.
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let pdq = |name: &str, pinned: bool| {
            let list = dir.path().join(format!("{name}.txt"));
            std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
            format!(
                "[models.{name}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
                 categories = {{ 1 = \"known\" }}\nkeep_in_memory = {pinned}\n",
                list.display()
            )
        };
        let config = config_in(
            &dir,
            &format!("{}{}", pdq("slow", true), pdq("other", false)),
        );
        let storage = apollo_storage::open(&config.database).await.unwrap();
        // Its weights take as long as the test says.
        let held = crate::testing::HeldLoad::new("slow");
        let engine = crate::testing::engine_with_load_hook(
            Arc::new(config.clone()),
            storage,
            None,
            "n".into(),
            crate::Lifecycle::new(),
            held.hook(),
        );
        let waiting = tokio::spawn({
            let engine = engine.clone();
            async move { engine.preloads_attempted().await }
        });
        assert!(wait_within(Duration::from_secs(5), || held.held() == 1).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished(), "done while a pinned model loads");

        // Then nothing pinned is loading, though the old load goes on.
        let mut next = config.clone();
        if remove {
            next.models.remove("slow");
        } else {
            next.models.get_mut("slow").unwrap().keep_in_memory = false;
        }
        engine.reload(next, None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap_or_else(|_| panic!("still waiting after the reload (removed: {remove})"))
            .unwrap();
        held.release();
    }
}

#[tokio::test]
async fn the_sampler_reads_memory_only_with_a_cap() {
    for (max_memory, reads) in [("0", 0), ("4gb", 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(&dir, NSFW);
        config.app.max_memory = max_memory.into();
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), storage, None);
        let probed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe = {
            let probed = Arc::clone(&probed);
            move || {
                probed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(1 << 30)
            }
        };
        let inputs = engine.read_load(probe).await;
        assert_eq!(
            probed.load(std::sync::atomic::Ordering::SeqCst),
            reads,
            "max_memory = {max_memory}"
        );
        assert_eq!(inputs.memory.is_some(), reads > 0);
    }
}

// ------------------------------ blocklists ------------------------------

/// A `pdq` model `hash` matching against the database list `known`
/// (categories 1 = known, 2 = other) within `max_distance` bits, scanning
/// videos with 6 uniformly sampled frames one at a time.
fn pdq_db_config(max_distance: u32) -> String {
    format!(
        "[cache]\n[blocklist]\npoll_secs = 3600\n\
         [models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
         categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = {max_distance}\n\
         min_quality = 0\nmax_concurrent = 1\nvideo_strategy = \"s\"\n\
         [strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 6\n"
    )
}

/// The PDQ hash `hash` computes for the image `bytes`.
fn pdq_hex(bytes: &[u8]) -> String {
    let image = apollo_media::decode_image(bytes, None).unwrap();
    apollo_inference::pdq_hash(&image).0.to_string()
}

fn blocked(hash: &str, category: u32) -> apollo_domain::BlockedHash {
    apollo_domain::BlockedHash {
        hash: hash.to_string(),
        category,
        reference: Some("case 7".into()),
    }
}

/// Bits between the list entry `hash` and the closest of the image
/// `bytes`'s 8 dihedral hashes, as a `pdq` model with `match_rotations`
/// measures it.
fn pdq_distance(bytes: &[u8], hash: &str) -> u32 {
    let image = apollo_media::decode_image(bytes, None).unwrap();
    let entry: apollo_inference::PdqHash = hash.parse().unwrap();
    let (variants, _) = apollo_inference::pdq_dihedral_hashes(&image);
    variants.iter().map(|v| v.distance(&entry)).min().unwrap()
}

#[tokio::test]
async fn a_match_names_the_list_entry_it_came_from() {
    use apollo_domain::{ListMatch, Prediction};

    let f = fixture_with(&pdq_db_config(256)).await;
    let image = ppm(7);
    let exact = pdq_hex(&image);
    // Three bits from the image's hash, and a hash that is lower but farther.
    let near = {
        let mut h: apollo_inference::PdqHash = exact.parse().unwrap();
        h.0[0] ^= 0b111;
        h.to_string()
    };
    let far = "00".repeat(32);
    let (d_near, d_far) = (pdq_distance(&image, &near), pdq_distance(&image, &far));
    assert!(d_near > 0 && d_near < d_far, "{d_near} {d_far}");

    // Before the list exists, and for a list no model here matches against.
    assert!(matches!(
        f.engine.blocklist_get("known", &exact).await,
        Err(EngineError::Storage(
            apollo_storage::StorageError::NoSuchList(_)
        ))
    ));
    assert!(matches!(
        f.engine.blocklist_get("other", &exact).await,
        Err(EngineError::UnknownList(_))
    ));
    f.engine.blocklist_create("known", "admin").await.unwrap();
    f.engine
        .blocklist_add(
            "known",
            vec![
                blocked(&far, 1),
                blocked(&exact, 1),
                blocked(&near, 2),
                blocked(&far.replace("00", "11"), 2),
            ],
            "admin",
        )
        .await
        .unwrap();

    // Each category's closest entry, by the entry's own hash, with the
    // distance its score was made from.
    let c = classify_hash_output(&f.engine, &f.storage, upload(&f.engine, &image)).await;
    assert_eq!(
        c.matches,
        [
            ListMatch {
                hash: exact.clone(),
                category: 1,
                distance: 0,
                at: 0.0,
            },
            ListMatch {
                hash: near.clone(),
                category: 2,
                distance: d_near,
                at: 0.0,
            },
        ]
    );
    assert_eq!(
        c.predictions,
        [
            Prediction::new(1, "known", 1.0),
            Prediction::new(2, "other", 1.0 - d_near as f32 / 256.0),
        ]
    );

    // The entry behind a match, with its reference, read from the database.
    assert_eq!(
        f.engine.blocklist_get("known", &near).await.unwrap(),
        Some(blocked(&near, 2))
    );
    assert_eq!(
        f.engine
            .blocklist_get("known", &exact.to_uppercase())
            .await
            .unwrap(),
        Some(blocked(&exact, 1))
    );
    // Removed, the entry is gone, and the next match comes from the next
    // closest.
    f.engine
        .blocklist_remove("known", vec![exact.clone()], "admin")
        .await
        .unwrap();
    assert_eq!(f.engine.blocklist_get("known", &exact).await.unwrap(), None);
    let c = classify_hash_output(&f.engine, &f.storage, upload(&f.engine, &image)).await;
    assert_eq!(
        (c.matches[0].hash.as_str(), c.matches[0].distance),
        (far.as_str(), d_far)
    );
}

#[tokio::test]
async fn a_database_list_matches_what_was_written_and_is_not_cached() {
    let f = fixture_with(&format!("[app]\nmax_retries = 0\n{}", pdq_db_config(0))).await;
    let (image, other) = (ppm(7), ppm(99));
    let hash = pdq_hex(&image);
    assert_ne!(hash, pdq_hex(&other));

    // No list in the database yet: the load leaves it unloaded (counted as a
    // failed sync), and the model fails rather than match against nothing.
    f.engine.load_blocklists().await.unwrap();
    assert_eq!(f.engine.blocklist_copy_version("known"), None);
    let id = f
        .engine
        .submit(
            Submission {
                input: upload(&f.engine, &image),
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    let task = wait_terminal(&f.storage, &id).await;
    let result = &task.items[0].results["hash"];
    assert_eq!(
        (result.state, &result.output),
        (ModelState::Failed, &None),
        "{task:?}"
    );
    let error = result.error.clone().unwrap();
    assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{error:?}");
    // A failure of the model's own run carries its config revision, kept
    // through the item's failure.
    assert!(result.config_revision.is_some(), "{result:?}");
    assert_eq!(
        result.config_revision.as_deref(),
        f.engine.config_revision("hash").as_deref()
    );

    // Creating it through this instance loads it here.
    let header = f.engine.blocklist_create("known", "admin").await.unwrap();
    assert_eq!((header.version, header.count), (0, 0));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(0));
    let empty = classify_hash_output(&f.engine, &f.storage, upload(&f.engine, &image)).await;
    assert!(empty.predictions.is_empty(), "{empty:?}");
    assert_eq!(empty.list_version, Some(0));

    // A write applies here before it returns.
    let written = f
        .engine
        .blocklist_add("known", vec![blocked(&hash.to_uppercase(), 1)], "admin")
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (1, 1));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(1));
    for _ in 0..2 {
        // Twice: the second would come from the cache, if there were one.
        let c = classify_hash_output(&f.engine, &f.storage, upload(&f.engine, &image)).await;
        assert_eq!(
            c.predictions,
            [apollo_domain::Prediction::new(1, "known", 1.0)]
        );
        assert_eq!(c.list_version, Some(1));
    }
    assert_eq!(cache_hits(&f.engine), 0);
    assert_eq!(
        classify_hash(&f.engine, &f.storage, upload(&f.engine, &other)).await,
        Vec::<String>::new()
    );

    // The same write again changes nothing; a remove does.
    let again = f
        .engine
        .blocklist_add("known", vec![blocked(&hash, 1)], "admin")
        .await
        .unwrap();
    assert_eq!((again.version, again.changed), (1, 0));
    let removed = f
        .engine
        .blocklist_remove("known", vec![hash.clone()], "admin")
        .await
        .unwrap();
    assert_eq!((removed.version, removed.changed), (2, 1));
    let c = classify_hash_output(&f.engine, &f.storage, upload(&f.engine, &image)).await;
    assert!(c.predictions.is_empty(), "{c:?}");
    assert_eq!(c.list_version, Some(2));

    // Read back from the database.
    f.engine
        .blocklist_add("known", vec![blocked(&hash, 2)], "admin")
        .await
        .unwrap();
    let (page, header) = f.engine.blocklist_page("known", None, 10).await.unwrap();
    assert_eq!((header.version, header.count), (3, 1));
    assert_eq!(page, [blocked(&hash, 2)]);
    assert_eq!(f.engine.blocklist_version("known").await.unwrap(), header);

    let status = f.engine.status().await;
    assert_eq!(
        status.blocklists,
        [crate::BlocklistStatus {
            list: "known".into(),
            version: Some(3),
            entries: 1,
            stored_version: Some(3),
            sync_failures: 1,
        }]
    );
    let text = f.engine.metrics_text().await;
    for line in [
        "apollo_blocklist_applied_version{list=\"known\"} 3",
        "apollo_blocklist_entries{list=\"known\"} 1",
        "apollo_blocklist_sync_failures_total{list=\"known\"} 1",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
}

#[tokio::test]
async fn blocklist_writes_are_checked_before_anything_is_written() {
    let toml = pdq_db_config(0).replace("poll_secs = 3600", "poll_secs = 3600\nmax_entries = 2");
    let f = fixture_with(&toml).await;
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let hash = |n: u8| format!("{n:02x}").repeat(32);

    for (list, adds, needle) in [
        (
            "other",
            vec![blocked(&hash(1), 1)],
            "no model here matches against blocklist 'other'",
        ),
        (
            "known",
            vec![blocked(&hash(1), 9)],
            "hashes[0]: category 9 is not one of",
        ),
        (
            "known",
            vec![
                blocked(&hash(1), 1),
                blocked(&hash(2), 1),
                blocked(&hash(3), 1),
            ],
            "would hold 3 entries, over the 2 of [blocklist].max_entries",
        ),
        (
            "known",
            vec![blocked("abc", 1)],
            "adds[0] is not a PDQ hash",
        ),
    ] {
        let err = f
            .engine
            .blocklist_add(list, adds, "admin")
            .await
            .unwrap_err();
        assert!(err.to_string().contains(needle), "{err}");
    }
    assert!(matches!(
        f.engine.blocklist_version("other").await,
        Err(EngineError::UnknownList(_))
    ));
    assert_eq!(
        f.engine.blocklist_version("known").await.unwrap().version,
        0
    );

    // Entries the list holds already don't count again.
    f.engine
        .blocklist_add(
            "known",
            vec![blocked(&hash(1), 1), blocked(&hash(2), 1)],
            "admin",
        )
        .await
        .unwrap();
    f.engine
        .blocklist_add("known", vec![blocked(&hash(2), 2)], "admin")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_sync_reads_each_change_once() {
    let f = fixture_with(&pdq_db_config(0)).await;
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let unknown = || {
        f.engine
            .inner
            .metrics
            .blocklist("known")
            .unknown_categories
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    // Written straight to the database, as another instance whose models
    // name category 9 would.
    let hash = |n: u8| format!("{n:02x}").repeat(32);
    f.storage
        .blocklist_apply("known", &[blocked(&hash(1), 9)], &[], "other")
        .await
        .unwrap();
    f.engine.sync_blocklists().await;
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(1));
    assert_eq!(unknown(), 1);
    // Later versions don't read version 1's rows again.
    for n in 2..4 {
        f.storage
            .blocklist_apply("known", &[blocked(&hash(n), 1)], &[], "other")
            .await
            .unwrap();
        f.engine.sync_blocklists().await;
        assert_eq!(f.engine.blocklist_copy_version("known"), Some(u64::from(n)));
    }
    assert_eq!(unknown(), 1, "an unknown category counted again");
    assert!(f.engine.blocklist_copy_has("known", &hash(1)));
    assert_eq!(f.engine.status().await.blocklists[0].sync_failures, 0);
}

/// A reload that moves a model from a database list to a `hash_list` file
/// while a run waits for the old worker's weights: the run matches the old
/// worker's hashes against the database list, as that worker's config says,
/// rather than drop them and read as matching nothing. A regression guard:
/// a run's handle is pinned to its snapshot, so this held before `loaded`
/// took the worker and its config from one snapshot too, and `unmatched`
/// (tested on its own in the scheduler) is the fail-safe behind both.
#[tokio::test]
async fn a_reload_while_a_database_list_model_loads_still_matches_its_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_db_config(0));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let held = crate::testing::HeldLoad::new("hash");
    let engine = crate::testing::engine_with_load_hook(
        Arc::new(config),
        storage.clone(),
        None,
        "n".into(),
        crate::Lifecycle::new(),
        held.hook(),
    );
    let image = ppm(7);
    let hash = pdq_hex(&image);
    engine.blocklist_create("known", "admin").await.unwrap();
    engine
        .blocklist_add("known", vec![blocked(&hash, 1)], "admin")
        .await
        .unwrap();

    let id = engine
        .submit(
            Submission {
                input: upload(&engine, &image),
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(wait_within(Duration::from_secs(5), || held.held() == 1).await);

    // The same model on a file that doesn't list the image.
    let list = dir.path().join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let file_mode = pdq_db_config(0).replace(
        "hash_source = \"database\"\nlist = \"known\"",
        &format!("hash_list = \"{}\"", list.display()),
    );
    let report = engine
        .reload(config_in(&dir, &file_mode), None)
        .await
        .unwrap();
    assert_eq!(report.models.reloaded, ["hash"]);
    held.release();

    let task = wait_terminal(&storage, &id).await;
    let result = &task.items[0].results["hash"];
    let Some(apollo_domain::ModelOutput::Classification(c)) = &result.output else {
        panic!("no classification in {task:?}");
    };
    assert_eq!(
        c.predictions,
        [apollo_domain::Prediction::new(1, "known", 1.0)],
        "{task:?}"
    );
    assert_eq!(c.list_version, Some(1));
}

/// Status reads the lists' versions beside the counts: a list read the
/// database doesn't answer costs only that version.
#[tokio::test]
async fn a_slow_blocklist_read_doesnt_cost_status_the_counts() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_db_config(0));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite);
    let engine = Engine::new(Arc::new(config), Arc::new(store), None);
    engine.blocklist_create("known", "admin").await.unwrap();

    gate.hold_call("blocklist_header");
    let status = engine.status_within(Duration::from_millis(300)).await;
    assert!(status.stored.is_some(), "the counts were lost: {status:?}");
    assert_eq!(
        (
            status.blocklists[0].version,
            status.blocklists[0].stored_version
        ),
        (Some(0), None)
    );

    gate.release_call();
    let status = engine.status_within(Duration::from_secs(5)).await;
    assert!(status.stored.is_some());
    assert_eq!(status.blocklists[0].stored_version, Some(0));
}

#[tokio::test]
async fn a_scan_matches_every_frame_against_the_list_it_started_with() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Any frame matches any entry.
    let config = config_in(&dir, &pdq_db_config(256));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite.clone());
    let storage: Arc<dyn Storage> = Arc::new(store);
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    engine.blocklist_create("known", "admin").await.unwrap();

    let video = apollo_media::testing::sample_video(dir.path());
    let path = engine.ensure_upload_dir().unwrap().join("clip.mp4");
    std::fs::copy(&video, &path).unwrap();
    // Held at its second frame checkpoint (one frame per batch).
    gate.shut_after("append_samples", false);
    let id = engine
        .submit(
            Submission {
                input: Input::Bytes {
                    path,
                    kind: MediaKind::Video,
                },
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !gate.is_shut() {
        assert!(Instant::now() < deadline, "no checkpoint");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Meanwhile an entry lands in the database, and this instance's copy.
    sqlite
        .blocklist_apply("known", &[blocked(&"ab".repeat(32), 1)], &[], "admin")
        .await
        .unwrap();
    engine.sync_blocklist_from(sqlite.as_ref(), "known").await;
    assert_eq!(engine.blocklist_copy_version("known"), Some(1));
    gate.open();

    let task = wait_terminal(&sqlite, &id).await;
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &task.items[0].results["hash"].output else {
        panic!("no scan in {task:?}");
    };
    assert_eq!(scan.samples.len(), 6, "{scan:?}");
    for s in &scan.samples {
        assert_eq!(s.classification.list_version, Some(0), "{s:?}");
        assert!(s.classification.predictions.is_empty(), "{s:?}");
    }
    assert!(scan.aggregated.predictions.is_empty(), "{scan:?}");
    assert!(scan.aggregated.matches.is_empty(), "{scan:?}");
    // Checked against the list, and nothing matched.
    let r = &task.items[0].results["hash"];
    assert!(!r.triggered() && !r.low_quality, "{r:?}");

    // The next scan matches against the new version.
    let again = engine.ensure_upload_dir().unwrap().join("again.mp4");
    std::fs::copy(&video, &again).unwrap();
    let id = engine
        .submit(
            Submission {
                input: Input::Bytes {
                    path: again,
                    kind: MediaKind::Video,
                },
                run: Run::Models(vec!["hash".into()]),
                metadata: Default::default(),
                request_id: None,
                content_hash: None,
            },
            None,
        )
        .await
        .unwrap()
        .id;
    let task = wait_terminal(&sqlite, &id).await;
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &task.items[0].results["hash"].output else {
        panic!("no scan in {task:?}");
    };
    assert!(
        scan.samples
            .iter()
            .all(|s| s.classification.list_version == Some(1)
                && s.classification.predictions.len() == 1),
        "{scan:?}"
    );
    assert_eq!(task.items[0].results["hash"].triggered_labels, [1]);
    // Each frame names the entry; the scan names it once, with the closest
    // any frame came and the first frame that came that close.
    let entry = "ab".repeat(32);
    let frames: Vec<(f64, u32)> = scan
        .samples
        .iter()
        .map(|s| {
            let m = &s.classification.matches;
            assert_eq!(m.len(), 1, "{s:?}");
            assert_eq!((m[0].hash.as_str(), m[0].category), (entry.as_str(), 1));
            (s.start, m[0].distance)
        })
        .collect();
    let closest = frames.iter().map(|f| f.1).min().unwrap();
    let first = frames.iter().find(|f| f.1 == closest).unwrap().0;
    assert_eq!(
        scan.aggregated.matches,
        [apollo_domain::ListMatch {
            hash: entry,
            category: 1,
            distance: closest,
            at: first,
        }]
    );
    // Each frame's score is its own distance's.
    for s in &scan.samples {
        let d = s.classification.matches[0].distance;
        assert_eq!(
            s.classification.predictions[0].score,
            1.0 - d as f32 / 256.0
        );
    }
}

#[tokio::test]
async fn a_removal_by_reference_applies_here_before_it_returns() {
    let f = fixture_with(&pdq_db_config(0)).await;
    let (image, other) = (ppm(7), ppm(99));
    let (hash, other_hash) = (pdq_hex(&image), pdq_hex(&other));
    assert!(matches!(
        f.engine
            .blocklist_remove_reference("other", "case 7", "admin")
            .await,
        Err(EngineError::UnknownList(_))
    ));
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let kept = apollo_domain::BlockedHash {
        reference: Some("case 8".into()),
        ..blocked(&other_hash, 2)
    };
    f.engine
        .blocklist_add("known", vec![blocked(&hash, 1), kept.clone()], "admin")
        .await
        .unwrap();
    assert_eq!(
        classify_hash(&f.engine, &f.storage, upload(&f.engine, &image)).await,
        ["known"]
    );

    // Removed by its reference: gone from this instance's copy at once.
    let removed = f
        .engine
        .blocklist_remove_reference("known", "case 7", "admin")
        .await
        .unwrap();
    assert_eq!((removed.version, removed.changed), (2, 1));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(2));
    assert!(!f.engine.blocklist_copy_has("known", &hash));
    assert!(f.engine.blocklist_copy_has("known", &other_hash));
    let c = classify_hash_output(&f.engine, &f.storage, upload(&f.engine, &image)).await;
    assert!(c.predictions.is_empty(), "{c:?}");
    assert_eq!(c.list_version, Some(2));
    assert_eq!(
        classify_hash(&f.engine, &f.storage, upload(&f.engine, &other)).await,
        ["other"]
    );
    // Again: nothing to remove, no version.
    let again = f
        .engine
        .blocklist_remove_reference("known", "case 7", "admin")
        .await
        .unwrap();
    assert_eq!((again.version, again.changed), (2, 0));
    let (page, _) = f.engine.blocklist_page("known", None, 10).await.unwrap();
    assert_eq!(page, [kept]);
}

/// [`pdq_db_config`] with `emit_hashes`, and two more `pdq` models on the
/// list: `twin`, also returning hashes, and `plain`, which doesn't.
fn pdq_db_emitting_config() -> String {
    let model = |name: &str, emit: bool| {
        format!(
            "[models.{name}]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
             list = \"known\"\ncategories = {{ 1 = \"known\", 2 = \"other\" }}\n\
             min_quality = 0\nemit_hashes = {emit}\n"
        )
    };
    format!(
        "{}{}{}",
        pdq_db_config(0).replace("min_quality = 0\n", "min_quality = 0\nemit_hashes = true\n"),
        model("twin", true),
        model("plain", false)
    )
}

#[tokio::test]
async fn a_finished_tasks_hashes_go_on_a_list() {
    use crate::TaskHashes;

    let f = fixture_with(&pdq_db_emitting_config()).await;
    // A model whose list never loaded fails: the list comes first.
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let image = ppm(7);
    let hash = pdq_hex(&image);
    let task = run_to_end(
        &f.engine,
        &f.storage,
        upload(&f.engine, &image),
        Run::Models(vec!["hash".into(), "twin".into(), "plain".into()]),
    )
    .await;
    assert_eq!(task.state, TaskState::Completed, "{task:?}");

    // Every result's hashes, each once (two models returned the same one).
    let all = crate::task_hashes(&task, &TaskHashes::default()).unwrap();
    assert_eq!(all, std::slice::from_ref(&hash));
    let pick = |model: Option<&str>, hashes: Vec<String>, between| TaskHashes {
        model: model.map(str::to_string),
        hashes,
        between,
    };
    assert_eq!(
        crate::task_hashes(&task, &pick(Some("twin"), vec![], None)).unwrap(),
        std::slice::from_ref(&hash)
    );
    assert_eq!(
        crate::task_hashes(&task, &pick(None, vec![hash.to_uppercase()], None)).unwrap(),
        std::slice::from_ref(&hash)
    );
    // A model that returned none, one the task never ran, a hash it doesn't
    // have, and a time range (an image has no frames).
    let other = "ab".repeat(32);
    for (p, refused) in [
        (
            pick(Some("plain"), vec![], None),
            "model 'plain' returned no PDQ hashes",
        ),
        (
            pick(Some("nope"), vec![], None),
            "no result of model 'nope'",
        ),
        (
            pick(None, vec![hash.clone(), other.clone()], None),
            "hashes[1] is not among the PDQ hashes selected",
        ),
        (
            pick(None, vec![hash.clone(), hash.to_uppercase()], None),
            "hashes[1] repeats an earlier hash",
        ),
        (
            pick(None, vec!["abc".into()], None),
            "hashes[0] is not a PDQ hash",
        ),
        (
            pick(None, vec![], Some((0.0, 10.0))),
            "of a video frame from 0 to 10",
        ),
    ] {
        let e = crate::task_hashes(&task, &p).unwrap_err();
        assert!(e.to_string().contains(refused), "{e}");
        assert!(!e.to_string().contains(&other), "{e}");
        let precondition = matches!(e, EngineError::Precondition(_));
        assert_eq!(
            precondition,
            refused.contains("returned no") || refused.contains("video frame"),
            "{e:?}"
        );
    }

    // Refused, writing nothing: a list no model here matches against, a
    // category the models don't name, and a task not finished.
    let add = |category: u32, pick: TaskHashes| {
        let (engine, task) = (f.engine.clone(), task.clone());
        async move {
            engine
                .blocklist_add_task(
                    "known",
                    &task,
                    &pick,
                    category,
                    Some("case 9".into()),
                    "admin",
                )
                .await
        }
    };
    assert!(matches!(
        f.engine
            .blocklist_add_task("other", &task, &TaskHashes::default(), 1, None, "admin")
            .await,
        Err(EngineError::UnknownList(_))
    ));
    assert!(matches!(
        add(9, TaskHashes::default()).await,
        Err(EngineError::Invalid(_))
    ));
    let unfinished = Task {
        state: TaskState::Processing,
        ..task.clone()
    };
    assert!(matches!(
        f.engine
            .blocklist_add_task(
                "known",
                &unfinished,
                &TaskHashes::default(),
                1,
                None,
                "admin"
            )
            .await,
        Err(EngineError::Precondition(_))
    ));
    assert_eq!(f.engine.blocklist_copy_version("known"), Some(0));

    // Added with the category and reference, and matched at once.
    let written = add(1, TaskHashes::default()).await.unwrap();
    assert_eq!((written.version, written.changed), (1, 1));
    assert_eq!(
        f.engine.blocklist_get("known", &hash).await.unwrap(),
        Some(apollo_domain::BlockedHash {
            hash: hash.clone(),
            category: 1,
            reference: Some("case 9".into()),
        })
    );
    assert_eq!(
        classify_hash(&f.engine, &f.storage, upload(&f.engine, &image)).await,
        ["known"]
    );
    // Again: left alone.
    let again = add(1, TaskHashes::default()).await.unwrap();
    assert_eq!((again.version, again.changed), (1, 0));
}

#[tokio::test]
async fn a_videos_frame_hashes_go_on_a_list_by_time() {
    use crate::TaskHashes;

    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let f = fixture_with(&pdq_db_emitting_config()).await;
    f.engine.blocklist_create("known", "admin").await.unwrap();
    let video = apollo_media::testing::sample_video(f._dir.path());
    let path = f.engine.ensure_upload_dir().unwrap().join("clip.mp4");
    std::fs::copy(&video, &path).unwrap();
    let input = Input::Bytes {
        path,
        kind: MediaKind::Video,
    };
    let task = run_to_end(
        &f.engine,
        &f.storage,
        input,
        Run::Models(vec!["hash".into()]),
    )
    .await;
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &task.items[0].results["hash"].output else {
        panic!("no scan in {task:?}");
    };
    let frames = &scan.aggregated.hashes;
    assert!(frames.len() > 2, "{frames:?}");

    // The frames up to the second hash's time, both ends included.
    let to = frames[1].at;
    let early: Vec<String> = frames
        .iter()
        .filter(|h| h.at <= to)
        .map(|h| h.hash.clone())
        .collect();
    assert!(early.len() >= 2 && early.len() < frames.len(), "{frames:?}");
    let between = TaskHashes {
        between: Some((0.0, to)),
        ..TaskHashes::default()
    };
    assert_eq!(crate::task_hashes(&task, &between).unwrap(), early);
    // From the first hash's time exactly: one fewer.
    let later = TaskHashes {
        between: Some((frames[1].at, to)),
        ..TaskHashes::default()
    };
    assert_eq!(
        crate::task_hashes(&task, &later).unwrap(),
        early[early.len() - 1..]
    );
    // A hash outside the range is refused, by its place.
    let outside = TaskHashes {
        hashes: vec![frames[frames.len() - 1].hash.clone()],
        ..between.clone()
    };
    let e = crate::task_hashes(&task, &outside).unwrap_err();
    assert!(e.to_string().contains("hashes[0]"), "{e}");

    let written = f
        .engine
        .blocklist_add_task("known", &task, &between, 2, None, "admin")
        .await
        .unwrap();
    assert_eq!((written.version, written.changed), (1, early.len() as u64));
    let (page, _) = f.engine.blocklist_page("known", None, 100).await.unwrap();
    let mut stored: Vec<String> = page.into_iter().map(|e| e.hash).collect();
    let mut want = early.clone();
    stored.sort();
    want.sort();
    assert_eq!(stored, want);
}

/// The task `id` once it finished.
async fn wait_terminal(storage: &Arc<dyn Storage>, id: &str) -> Task {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let task = storage.get_task(id).await.unwrap().unwrap();
        if crate::aggregate::task_terminal(task.state) {
            return task;
        }
        assert!(Instant::now() < deadline, "{id} didn't finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ------------------------------- triggers -------------------------------

/// Run `run` on `input` with `engine`, and the task once it finished.
async fn run_to_end(engine: &Engine, storage: &Arc<dyn Storage>, input: Input, run: Run) -> Task {
    let submission = Submission {
        input,
        run,
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    wait_terminal(storage, &id).await
}

#[tokio::test]
async fn pdq_results_say_what_matched_and_when_an_image_could_not_be_checked() {
    let dir = tempfile::tempdir().unwrap();
    // Matches any image, as category 1.
    let toml = pdq_config(dir.path(), 1);
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let hash = || Run::Models(vec!["hash".into()]);
    let result = |task: &Task| task.items[0].results["hash"].clone();

    let task = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), hash()).await;
    let r = result(&task);
    assert_eq!(r.state, ModelState::Done);
    assert_eq!(
        (r.triggered_labels.as_slice(), r.low_quality),
        (&[1][..], false)
    );
    // The list entry it matched.
    let Some(apollo_domain::ModelOutput::Classification(c)) = &r.output else {
        panic!("no classification in {r:?}");
    };
    let entry = "ab".repeat(32);
    assert_eq!(
        c.matches,
        [apollo_domain::ListMatch {
            hash: entry.clone(),
            category: 1,
            distance: pdq_distance(&ppm(7), &entry),
            at: 0.0,
        }]
    );
    // From the cache: the same, matches included.
    let task = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), hash()).await;
    assert_eq!(cache_hits(&engine), 1);
    assert_eq!(result(&task), r);

    // Below `min_quality`: no match, and it says it could not check.
    engine
        .reload(
            config_in(
                &dir,
                &toml.replace("min_quality = 0\n", "min_quality = 100\n"),
            ),
            None,
        )
        .await
        .unwrap();
    for _ in 0..2 {
        let task = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), hash()).await;
        let r = result(&task);
        assert_eq!(r.state, ModelState::Done);
        assert!(r.triggered_labels.is_empty() && r.low_quality, "{r:?}");
    }
    assert_eq!(cache_hits(&engine), 2, "the second from the cache");

    // Checked, and nothing within reach: clean.
    engine
        .reload(
            config_in(
                &dir,
                &toml.replace("max_distance = 256", "max_distance = 0"),
            ),
            None,
        )
        .await
        .unwrap();
    let task = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), hash()).await;
    let r = result(&task);
    assert_eq!(r.state, ModelState::Done);
    assert!(r.triggered_labels.is_empty() && !r.low_quality, "{r:?}");
    let Some(apollo_domain::ModelOutput::Classification(c)) = &r.output else {
        panic!("no classification in {r:?}");
    };
    assert!(c.matches.is_empty(), "{c:?}");
}

#[tokio::test]
async fn a_result_from_the_url_cache_says_what_fired() {
    use apollo_domain::{Classification, ModelOutput, Prediction};

    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let key = engine.cache_key("hash").unwrap();

    // Both the url->content hint and the content's result are cached, so
    // nothing is fetched.
    let cases = [
        (
            "https://example.invalid/match.png",
            Classification::new(vec![Prediction::new(1, "known", 1.0)]),
            (vec![1], false),
        ),
        (
            "https://example.invalid/poor.png",
            Classification {
                low_quality: true,
                ..Classification::default()
            },
            (vec![], true),
        ),
    ];
    for (i, (url, output, want)) in cases.into_iter().enumerate() {
        let content = blake3_hex(url.as_bytes()).replace('0', "f");
        storage
            .cache_store(
                "t",
                &content,
                "hash",
                &key,
                &ModelOutput::Classification(output),
                Fence::Unchecked,
            )
            .await
            .unwrap();
        storage
            .url_cache_store(
                "t",
                &blake3_hex(url.as_bytes()),
                "hash",
                &key,
                &content,
                Fence::Unchecked,
            )
            .await
            .unwrap();
        let input = Input::Image(apollo_domain::Url {
            main: url.into(),
            fallback: None,
        });
        let task = run_to_end(&engine, &storage, input, Run::Models(vec!["hash".into()])).await;
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
        assert_eq!(cache_hits(&engine), i as u64 + 1);
        let r = &task.items[0].results["hash"];
        assert_eq!(r.state, ModelState::Done);
        assert_eq!((r.triggered_labels.clone(), r.low_quality), want, "{url}");
        assert_eq!(
            r.config_revision.as_deref(),
            engine.config_revision("hash").as_deref()
        );
    }
}

/// Two `pdq` models, `first` and `second`, both matching any image as
/// category 1, in the pipeline `p`: `first`'s gate stops it on category
/// `gate`.
fn gated_pipeline(dir: &std::path::Path, gate: u32) -> String {
    let list = dir.join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let model = |name: &str| {
        format!(
            "[models.{name}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
             categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = 256\nmin_quality = 0\n",
            list.display()
        )
    };
    format!(
        "{}{}[pipelines.p]\nsteps = [\n\
         {{ model = \"first\", order = 1, stop_if = {{ labels = [{gate}], threshold = 0.01 }} }},\n\
         {{ model = \"second\", order = 2 }},\n]\n",
        model("first"),
        model("second"),
    )
}

#[tokio::test]
async fn a_gate_that_fires_names_its_model_and_skips_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &gated_pipeline(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let pipeline = || Run::Pipeline("p".into());

    let task = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), pipeline()).await;
    assert_eq!(task.state, TaskState::Completed);
    let item = &task.items[0];
    assert_eq!(item.stopped_by.as_deref(), Some("first"));
    assert_eq!(item.results["first"].triggered_labels, [1]);
    assert_eq!(item.results["second"].state, ModelState::Skipped);
    assert!(item.results["second"].triggered_labels.is_empty());

    // A gate on another category doesn't fire: every step runs.
    engine
        .reload(config_in(&dir, &gated_pipeline(dir.path(), 2)), None)
        .await
        .unwrap();
    let task = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), pipeline()).await;
    let item = &task.items[0];
    assert_eq!(item.stopped_by, None);
    assert_eq!(item.results["second"].state, ModelState::Done);
    assert_eq!(item.results["second"].triggered_labels, [1]);

    // Resumed under that config after an earlier run's gate had fired: the
    // gate's name stays only while a later step it skipped stays SKIPPED.
    for (skipped, want) in [(false, None), (true, Some("first"))] {
        let mut item = Item::new(
            upload(&engine, &ppm(7)),
            vec!["first".into(), "second".into()],
            Some("p".into()),
        );
        if skipped {
            item.results.insert("second".into(), ModelResult::skipped());
        }
        let id = format!("resumed-{skipped}");
        let mut task = Task::new(&id, vec![item], None);
        task.state = TaskState::Processing;
        storage.create_task(&task, None, None).await.unwrap();
        assert!(
            storage
                .set_item_stopped_by(&id, 0, Some("first"), Fence::Unchecked)
                .await
                .unwrap()
        );
        let task = storage.get_task(&id).await.unwrap().unwrap();
        run_resumed(&engine, task).await;
        let item = &storage.get_task(&id).await.unwrap().unwrap().items[0];
        assert_eq!(item.state, ItemState::Completed);
        assert_eq!(item.stopped_by.as_deref(), want, "skipped: {skipped}");
        let second = if skipped {
            ModelState::Skipped
        } else {
            ModelState::Done
        };
        assert_eq!(item.results["second"].state, second);
    }
}

#[tokio::test]
async fn a_pdq_scan_fires_on_frames_that_matched_and_says_when_none_could_be_hashed() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    // Every frame matches as category 1, and its trigger marks segments.
    let toml = format!(
        "{}min_quality = 50\nvideo_strategy = \"s\"\ntrigger = {{ labels = [1], threshold = 0.01 }}\n\
         [strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n",
        pdq_config(dir.path(), 1)
            .replace("[cache]\n", "")
            .replace("min_quality = 0\n", "")
    );
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let video = apollo_media::testing::sample_video(dir.path());
    let clip = |name: &str| {
        let path = engine.ensure_upload_dir().unwrap().join(name);
        std::fs::copy(&video, &path).unwrap();
        Input::Bytes {
            path,
            kind: MediaKind::Video,
        }
    };
    let hash = || Run::Models(vec!["hash".into()]);

    let task = run_to_end(&engine, &storage, clip("a.mp4"), hash()).await;
    let r = &task.items[0].results["hash"];
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &r.output else {
        panic!("no scan in {task:?}");
    };
    assert!(!scan.segments.is_empty(), "{scan:?}");
    assert_eq!(
        (r.triggered_labels.as_slice(), r.low_quality),
        (&[1][..], false)
    );

    // A video of one colour: no frame good enough to hash.
    let flat = engine.ensure_upload_dir().unwrap().join("flat.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=gray:size=64x48:rate=10")
        .args(["-t", "4", "-pix_fmt", "yuv420p"])
        .arg(&flat)
        .status()
        .is_ok_and(|s| s.success());
    assert!(made, "could not create the flat video");
    let flat = Input::Bytes {
        path: flat,
        kind: MediaKind::Video,
    };
    let task = run_to_end(&engine, &storage, flat, hash()).await;
    let r = &task.items[0].results["hash"];
    assert_eq!(r.state, ModelState::Done);
    assert!(r.triggered_labels.is_empty() && r.low_quality, "{r:?}");
}

// --------------------------- config revisions ---------------------------

#[tokio::test]
async fn a_scan_resumed_from_saved_frames_carries_no_config_revision() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let toml = format!(
        "{}video_strategy = \"s\"\n\
         [strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n",
        pdq_config(dir.path(), 1).replace("[cache]\n", "")
    );
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let video = apollo_media::testing::sample_video(dir.path());
    let clip = |name: &str| {
        let path = engine.ensure_upload_dir().unwrap().join(name);
        std::fs::copy(&video, &path).unwrap();
        Input::Bytes {
            path,
            kind: MediaKind::Video,
        }
    };

    // A whole scan records the revision.
    let task = run_to_end(
        &engine,
        &storage,
        clip("a.mp4"),
        Run::Models(vec!["hash".into()]),
    )
    .await;
    let r = &task.items[0].results["hash"];
    assert_eq!(r.state, ModelState::Done);
    assert!(r.config_revision.is_some(), "{r:?}");
    assert_eq!(
        r.config_revision.as_deref(),
        engine.config_revision("hash").as_deref()
    );
    let Some(apollo_domain::ModelOutput::Scan(scan)) = &r.output else {
        panic!("no scan in {task:?}");
    };

    // One that resumes from a frame an interrupted run saved (whose config
    // nothing records) carries none.
    let mut resumed = Task::new(
        "resumed",
        vec![Item::new(clip("b.mp4"), vec!["hash".into()], None)],
        None,
    );
    resumed.state = TaskState::Processing;
    storage.create_task(&resumed, None, None).await.unwrap();
    storage
        .upsert_model_result(
            "resumed",
            0,
            "hash",
            &ModelResult::processing(),
            Fence::Unchecked,
        )
        .await
        .unwrap();
    storage
        .append_samples("resumed", 0, "hash", &scan.samples[..1], Fence::Unchecked)
        .await
        .unwrap();
    let resumed = storage.get_task("resumed").await.unwrap().unwrap();
    run_resumed(&engine, resumed).await;
    let task = storage.get_task("resumed").await.unwrap().unwrap();
    let r = &task.items[0].results["hash"];
    assert_eq!(r.state, ModelState::Done, "{task:?}");
    assert_eq!(r.config_revision, None, "{r:?}");
}

#[tokio::test]
async fn a_result_records_the_config_revision_it_was_given_under() {
    let dir = tempfile::tempdir().unwrap();
    let toml = |threshold: f32| {
        format!(
            "{}trigger = {{ labels = [1], threshold = {threshold} }}\n",
            pdq_config(dir.path(), 1)
        )
    };
    let config = config_in(&dir, &toml(0.5));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let hash = || Run::Models(vec!["hash".into()]);
    let revision = |task: &Task| task.items[0].results["hash"].config_revision.clone();

    let first = engine.config_revision("hash").unwrap().to_string();
    assert!(first.starts_with("cfg1:"), "{first}");
    let fresh = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), hash()).await;
    assert_eq!(fresh.items[0].results["hash"].state, ModelState::Done);
    assert_eq!(revision(&fresh).as_deref(), Some(first.as_str()));
    // From the cache: the same.
    let cached = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), hash()).await;
    assert_eq!(cache_hits(&engine), 1);
    assert_eq!(revision(&cached), revision(&fresh));
    // A plain set of models follows no pipeline.
    assert_eq!(fresh.items[0].pipeline_revision, None);

    // Another threshold: new results carry another revision, the ones given
    // before keep theirs.
    engine
        .reload(config_in(&dir, &toml(0.9)), None)
        .await
        .unwrap();
    let second = engine.config_revision("hash").unwrap().to_string();
    assert_ne!(second, first);
    let after = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), hash()).await;
    assert_eq!(revision(&after).as_deref(), Some(second.as_str()));
    let before = storage.get_task(&fresh.id).await.unwrap().unwrap();
    assert_eq!(revision(&before).as_deref(), Some(first.as_str()));
    // ListModels reports the current one.
    let catalog = engine.catalog().await.unwrap();
    assert_eq!(
        catalog.models[0].config_revision.as_deref(),
        Some(second.as_str())
    );

    // A scheduling setting leaves it as it was.
    engine
        .reload(
            config_in(&dir, &format!("{}priority = 5\ntimeout = 9\n", toml(0.9))),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        engine.config_revision("hash").as_deref(),
        Some(second.as_str())
    );
}

#[tokio::test]
async fn a_pipeline_task_records_the_revision_of_the_pipeline_it_ran() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &gated_pipeline(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let pipeline = || Run::Pipeline("p".into());
    let current =
        |engine: &Engine| apollo_inference::pipeline_revision(&engine.config().pipelines["p"]);

    let first = current(&engine);
    let task = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), pipeline()).await;
    let item = &task.items[0];
    assert_eq!(item.pipeline_revision.as_deref(), Some(first.as_str()));
    // Each result, its model's revision; a skipped one, none.
    assert_eq!(
        item.results["first"].config_revision.as_deref(),
        engine.config_revision("first").as_deref()
    );
    assert_eq!(item.results["second"].state, ModelState::Skipped);
    assert_eq!(item.results["second"].config_revision, None);
    let catalog = engine.catalog().await.unwrap();
    assert_eq!(catalog.pipelines[0].revision, first);

    // Another gate: another revision for new tasks, not for the one before.
    engine
        .reload(config_in(&dir, &gated_pipeline(dir.path(), 2)), None)
        .await
        .unwrap();
    let second = current(&engine);
    assert_ne!(second, first);
    let after = run_to_end(&engine, &storage, upload(&engine, &ppm(7)), pipeline()).await;
    assert_eq!(
        after.items[0].pipeline_revision.as_deref(),
        Some(second.as_str())
    );
    assert_eq!(
        after.items[0].results["second"].config_revision.as_deref(),
        engine.config_revision("second").as_deref()
    );
    let before = storage.get_task(&task.id).await.unwrap().unwrap();
    assert_eq!(
        before.items[0].pipeline_revision.as_deref(),
        Some(first.as_str())
    );
}

#[tokio::test]
async fn a_deleted_task_leaves_a_tombstone_that_refuses_its_key() {
    let f = fixture_with(NSFW).await;
    let upload = staged_upload(&f.engine, "deleted.bin");
    let mut earlier = task(
        "earlier",
        TaskState::Completed,
        ItemState::Completed,
        Some(upload.clone()),
    );
    earlier.request_id = Some("order-7".into());
    earlier.owner = Some("alice".into());
    earlier.metadata.insert("record".into(), "7".into());
    earlier.items[0].content_hash = Some("c1".into());
    let storage = f.storage.clone();
    storage.create_task(&earlier, None, None).await.unwrap();
    let output = apollo_domain::ModelOutput::Classification(Default::default());
    for content in ["c1", "c2"] {
        storage
            .cache_store("earlier", content, "m", "rev", &output, Fence::Unchecked)
            .await
            .unwrap();
    }
    let tomb = f.engine.delete_task("earlier").await.unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    assert!(tomb.items.is_empty() && tomb.metadata.is_empty());
    assert_eq!(tomb.request_id.as_deref(), Some("order-7"));
    assert_eq!(tomb.owner.as_deref(), Some("alice"));
    assert!(!upload.exists(), "the staged upload is removed");
    assert!(
        storage
            .cache_lookup("c1", "m", "rev", 0)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .cache_lookup("c2", "m", "rev", 0)
            .await
            .unwrap()
            .is_some()
    );
    // The key is not run again: a resubmission is refused (whatever it
    // holds), and the tombstone stays the key's task.
    let resubmit = Submission {
        request_id: Some("order-7".into()),
        ..local_file_submission()
    };
    let err = f
        .engine
        .submit(resubmit.clone(), Some("alice".into()))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Precondition(m) if m == "task 'earlier' was deleted; use a new request_id"),
        "{err}"
    );
    assert_eq!(
        f.engine
            .find_request_settled(Some("alice"), "order-7")
            .await
            .unwrap()
            .as_deref(),
        Some("earlier")
    );
    // Another owner's same key is another task.
    let other = f.engine.submit(resubmit, Some("bob".into())).await.unwrap();
    assert!(!other.existing);

    // Deleting again, or cancelling it, leaves it as it is.
    assert_eq!(f.engine.delete_task("earlier").await.unwrap(), tomb);
    f.engine.cancel("earlier").await.unwrap();
    assert_eq!(f.engine.get_task("earlier").await.unwrap().unwrap(), tomb);
    assert!(matches!(
        f.engine.delete_task("missing").await,
        Err(EngineError::UnknownTask(_))
    ));

    // Listed only when asked for by name; counted in the status.
    let alice = TaskQuery {
        owner: Some(Some("alice".into())),
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    };
    assert!(f.engine.list_tasks(&alice).await.unwrap().tasks.is_empty());
    let deleted = f
        .engine
        .list_tasks(&TaskQuery {
            states: vec![TaskState::Deleted],
            ..alice
        })
        .await
        .unwrap();
    assert_eq!(deleted.tasks, [tomb]);
    assert_eq!(f.engine.status().await.stored.unwrap().tasks.deleted, 1);
    let metrics = f.engine.metrics_text().await;
    assert!(
        metrics.contains("apollo_tasks{state=\"deleted\"} 1"),
        "{metrics}"
    );
}

#[tokio::test]
async fn deleting_a_running_task_stops_it_with_no_webhook() {
    let sink = Arc::new(Recorder::default());
    let (engine, storage, _dir) =
        engine_with_sink("[app]\nmax_concurrent = 1\n", sink.clone()).await;
    // The only slot is taken, so the item waits for it.
    let slot = engine.inner.gate.clone().acquire(0).await;
    let input = upload(&engine, b"bytes");
    let Input::Bytes { path, .. } = &input else {
        unreachable!()
    };
    let path = path.clone();
    let id = engine
        .submit(
            Submission {
                input,
                request_id: Some("r".into()),
                ..local_file_submission()
            },
            None,
        )
        .await
        .unwrap()
        .id;
    assert!(
        wait_within(Duration::from_secs(5), || engine.inner.gate.snapshot().2
            == 1)
        .await,
        "the item waits for the slot"
    );
    assert_eq!(run_lost(&engine, &id), Some(false));
    assert!(engine.inner.uploads.lock().unwrap().contains(&path));
    let mut watch = engine.watch(&id);
    assert_eq!(
        watch.next().await.unwrap().unwrap().state,
        TaskState::Processing
    );

    let tomb = engine.delete_task(&id).await.unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    // A watch yields the tombstone, and ends.
    let seen = tokio::time::timeout(Duration::from_secs(1), watch.next())
        .await
        .expect("the delete is announced")
        .unwrap()
        .unwrap();
    assert_eq!(seen, tomb);
    assert!(watch.next().await.unwrap().is_none());
    // The run stops at once, gives its place back and writes nothing more:
    // no cancelled state, no finished webhook.
    in_flight_drops_to_zero(&engine).await;
    assert!(
        wait_within(Duration::from_secs(5), || run_lost(&engine, &id).is_none()).await,
        "the run ended"
    );
    assert!(!path.exists(), "the upload is removed");
    assert!(engine.inner.uploads.lock().unwrap().is_empty());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(storage.get_task(&id).await.unwrap().unwrap(), tomb);
    assert!(storage.items_pending_webhook().await.unwrap().is_empty());
    assert!(
        !sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|(_, task, _)| *task == id),
        "no event for a deleted task"
    );
    drop(slot);
    assert_eq!(engine.inner.gate.snapshot(), (1, 0, 0));
    // Its key isn't run again.
    let again = engine
        .submit(
            Submission {
                request_id: Some("r".into()),
                ..local_file_submission()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(again, EngineError::Precondition(_)), "{again}");
}

#[tokio::test]
async fn a_run_whose_task_was_deleted_elsewhere_removes_its_upload() {
    let f = fixture().await;
    let upload = staged_upload(&f.engine, "elsewhere.bin");
    let token = "mine";
    f.storage
        .create_task(
            &task(
                "t",
                TaskState::Queued,
                ItemState::Queued,
                Some(upload.clone()),
            ),
            Some(&f.engine.lease(token)),
            None,
        )
        .await
        .unwrap();
    // Another instance deletes it, straight in the database, before this
    // run starts: the start finds the claim gone.
    f.storage.delete_task("t").await.unwrap().unwrap();
    assert!(upload.exists());
    let run = f
        .engine
        .register("t", token.into(), Instant::now())
        .unwrap();
    let task = task(
        "t",
        TaskState::Queued,
        ItemState::Queued,
        Some(upload.clone()),
    );
    let reservations = vec![f.engine.reserve_resumed(&["m".into()])];
    f.engine.run_task(task, run, reservations).await;
    assert!(
        !upload.exists(),
        "the run removes the deleted task's upload"
    );
    assert_eq!(
        f.storage.get_task("t").await.unwrap().unwrap().state,
        TaskState::Deleted
    );
}

#[tokio::test]
async fn a_run_that_ends_after_its_task_was_deleted_caches_nothing_and_removes_its_upload() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(store), None);
    let key = engine.cache_key("hash").unwrap();
    let content = blake3_hex(&ppm(7));
    let submit = |input: Input| Submission {
        input,
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let cached = || async {
        sqlite
            .cache_lookup(&content, "hash", &key, 0)
            .await
            .unwrap()
            .is_some()
    };
    let path_of = |input: &Input| match input {
        Input::Bytes { path, .. } => path.clone(),
        _ => unreachable!(),
    };

    // Held at its first storage call after the model started; the task is
    // deleted straight in the database meanwhile, as another instance would.
    let input = upload(&engine, &ppm(7));
    let path = path_of(&input);
    gate.shut_after("upsert_model_result", false);
    let id = engine.submit(submit(input), None).await.unwrap().id;
    assert!(
        wait_within(Duration::from_secs(10), || gate.is_shut()).await,
        "the model started"
    );
    let deleted = sqlite.delete_task(&id).await.unwrap().unwrap();
    assert_eq!(deleted.uploads, std::slice::from_ref(&path));
    assert!(path.exists(), "its run still has it");
    // This run never hears that its claim is gone: it just finishes.
    assert_eq!(run_lost(&engine, &id), Some(false));
    gate.open();
    assert!(
        wait_within(Duration::from_secs(10), || run_lost(&engine, &id).is_none()
            && !path.exists())
        .await,
        "the run ended and removed the upload"
    );
    assert!(!cached().await, "the deleted content is not cached again");
    let tomb = sqlite.get_task(&id).await.unwrap().unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    assert!(tomb.items.is_empty());

    // Deleted between its result's write and the cache's: not cached either.
    let input = upload(&engine, &ppm(7));
    gate.hold_call("cache_store");
    let id = engine.submit(submit(input), None).await.unwrap().id;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let task = sqlite.get_task(&id).await.unwrap().unwrap();
        if task.items[0].results["hash"].state == ModelState::Done {
            break;
        }
        assert!(Instant::now() < deadline, "no result: {task:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sqlite.delete_task(&id).await.unwrap().unwrap();
    gate.release_call();
    assert!(
        wait_within(Duration::from_secs(10), || run_lost(&engine, &id).is_none()).await,
        "the run ended"
    );
    assert!(!cached().await, "the deleted content is not cached again");

    // The same content in a task that isn't deleted is cached.
    let input = upload(&engine, &ppm(7));
    let id = engine.submit(submit(input), None).await.unwrap().id;
    wait_terminal(&sqlite, &id).await;
    assert!(cached().await);
}

#[tokio::test]
async fn content_whose_hash_was_not_stored_is_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let failing = crate::testing::FailFinish::new(sqlite.clone(), 0);
    let hash_failures = failing.hash_failures.clone();
    let engine = Engine::new(Arc::new(config), Arc::new(failing), None);
    let key = engine.cache_key("hash").unwrap();
    let content = blake3_hex(&ppm(7));
    let run = || async {
        let input = upload(&engine, &ppm(7));
        let task = run_to_end(&engine, &sqlite, input, Run::Models(vec!["hash".into()])).await;
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
        let cached = sqlite.cache_lookup(&content, "hash", &key, 0).await;
        (
            task.items[0].content_hash.clone(),
            cached.unwrap().is_some(),
        )
    };
    // A delete finds the cache entries by the hash stored with the item.
    hash_failures.store(1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(run().await, (None, false));
    assert_eq!(run().await, (Some(content.clone()), true));
}

#[tokio::test]
async fn a_delete_that_fails_halfway_stops_the_run_and_can_be_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &format!("[app]\nmax_concurrent = 1\n{NSFW}"));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let failing = crate::testing::FailFinish::new(sqlite.clone(), 0);
    failing
        .delete_failures
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let engine = Engine::new(Arc::new(config), Arc::new(failing), None);
    let slot = engine.inner.gate.clone().acquire(0).await;
    let input = upload(&engine, b"bytes");
    let Input::Bytes { path, .. } = input.clone() else {
        unreachable!()
    };
    let submission = Submission {
        input,
        ..local_file_submission()
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    assert!(
        wait_within(Duration::from_secs(5), || engine.inner.gate.snapshot().2
            == 1)
        .await,
        "the item waits for the slot"
    );
    let err = engine.delete_task(&id).await.unwrap_err();
    assert!(
        matches!(
            err,
            EngineError::Storage(apollo_storage::StorageError::Contended(_))
        ),
        "{err}"
    );
    // The run still stops at once, and takes its upload along.
    assert!(
        wait_within(Duration::from_secs(5), || run_lost(&engine, &id).is_none()
            && !path.exists())
        .await,
        "the run ended"
    );
    let tomb = engine.delete_task(&id).await.unwrap();
    assert_eq!(tomb.state, TaskState::Deleted);
    drop(slot);
}

#[tokio::test]
async fn no_webhook_event_is_sent_for_a_deleted_task() {
    let sink = Arc::new(Recorder::default());
    let dir = tempfile::tempdir().unwrap();
    let webhook = "[webhook]\nurl = \"http://127.0.0.1:1\"\n";
    let config = config_in(&dir, &format!("{webhook}{NSFW}"));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(store), Some(sink.clone()));
    let events = |id: &str| {
        let events = sink.0.lock().unwrap();
        events.iter().filter(|(_, task, _)| task == id).count()
    };

    // Finished, then deleted before its events go out.
    for id in ["kept", "gone"] {
        let t = task(id, TaskState::Completed, ItemState::Completed, None);
        sqlite.create_task(&t, None, None).await.unwrap();
    }
    engine.delete_task("gone").await.unwrap();
    for id in ["kept", "gone"] {
        engine.notify_item_change(id, 0).await;
        engine.deliver_webhook(id, 0).await;
    }
    assert!(
        wait_within(Duration::from_secs(5), || events("kept") == 1).await,
        "a task that isn't deleted has its event"
    );
    assert_eq!(events("gone"), 0);

    // Deleted while the delivery brings the task's state up to date.
    let t = task("late", TaskState::Processing, ItemState::Completed, None);
    sqlite.create_task(&t, None, None).await.unwrap();
    gate.shut_after("set_task_state", false);
    let sender = engine.clone();
    let delivery = tokio::spawn(async move { sender.deliver_webhook("late", 0).await });
    assert!(
        wait_within(Duration::from_secs(5), || gate.is_shut()).await,
        "the delivery finishes the task first"
    );
    sqlite.delete_task("late").await.unwrap().unwrap();
    gate.open();
    tokio::time::timeout(Duration::from_secs(5), delivery)
        .await
        .expect("the delivery ends")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(events("late"), 0);
}

#[tokio::test]
async fn a_submission_that_meets_a_deleted_task_while_storing_is_refused() {
    let (engine, storage, release, _dir) = held_engine(false).await;
    let submitting = {
        let engine = engine.clone();
        tokio::spawn(async move {
            let submission = Submission {
                request_id: Some("r".into()),
                ..local_file_submission()
            };
            engine.submit(submission, Some("alice".into())).await
        })
    };
    // It found no earlier task with its key, and waits to store its own.
    for _ in 0..200 {
        if engine.status().await.items_in_flight == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(engine.status().await.items_in_flight, 1);
    // Meanwhile another instance stores the key's task, and it is deleted.
    let id = crate::request_task_id(Some("alice"), "r");
    let mut earlier = task(&id, TaskState::Completed, ItemState::Completed, None);
    earlier.owner = Some("alice".into());
    earlier.request_id = Some("r".into());
    storage.create_task(&earlier, None, None).await.unwrap();
    storage.delete_task(&id).await.unwrap().unwrap();

    release.add_permits(1);
    let err = submitting.await.unwrap().unwrap_err();
    assert!(
        matches!(&err, EngineError::Precondition(m)
            if *m == format!("task '{id}' was deleted; use a new request_id")),
        "{err}"
    );
    in_flight_drops_to_zero(&engine).await;
    assert_eq!(
        storage.get_task(&id).await.unwrap().unwrap().state,
        TaskState::Deleted
    );
}

#[tokio::test]
async fn the_hourly_sweep_removes_only_old_uploads_of_this_process_tasks() {
    let f = fixture().await;
    let staged = |name: &str, age_secs: u64| {
        let path = staged_upload(&f.engine, name);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
        path
    };
    let deleted = staged("deleted.bin", 7200);
    let fresh = staged("fresh.bin", 60);
    let queued = staged("queued.bin", 7200);
    // A file no task here reads: perhaps of a server with another database.
    let other = staged("other.bin", 7200);
    for (id, path) in [
        ("deleted", &deleted),
        ("fresh", &fresh),
        ("queued", &queued),
    ] {
        let t = task(id, TaskState::Queued, ItemState::Queued, Some(path.clone()));
        f.storage.create_task(&t, None, None).await.unwrap();
        f.engine.note_uploads(&t);
    }
    // Deleted through another instance, while not running here.
    for id in ["deleted", "fresh"] {
        f.storage.delete_task(id).await.unwrap().unwrap();
    }
    f.engine.sweep_own_uploads().await;
    assert!(!deleted.exists(), "the deleted task's upload is removed");
    assert!(fresh.exists(), "a young file stays");
    assert!(queued.exists(), "a queued task keeps its upload");
    assert!(other.exists(), "another server's file is left alone");
    let known = || f.engine.inner.uploads.lock().unwrap().len();
    assert_eq!(known(), 2);
    // A file that went some other way is forgotten.
    std::fs::remove_file(&fresh).unwrap();
    f.engine.sweep_own_uploads().await;
    assert_eq!(known(), 1);
}

// -------------------------- results that fail to store --------------------------

/// An engine with the `toml` given, on SQLite behind a
/// [`Stalled`](crate::testing::Stalled) store whose calls can be made to fail.
async fn failing_engine(
    toml: impl FnOnce(&std::path::Path) -> String,
) -> (
    Engine,
    Arc<dyn Storage>,
    crate::testing::StallGate,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &toml(dir.path()));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (store, gate) = crate::testing::Stalled::new(sqlite.clone());
    let engine = Engine::new(Arc::new(config), Arc::new(store), None);
    (engine, sqlite, gate, dir)
}

fn hash_only() -> Run {
    Run::Models(vec!["hash".into()])
}

/// `hash` gates `nsfw` (never loaded): any image stops the pipeline after
/// `hash`, so `nsfw` is Skipped.
fn gated_by_hash(dir: &std::path::Path, max_retries: u32) -> String {
    format!(
        "[app]\nmax_retries = {max_retries}\n{}{NSFW}\
         [pipelines.gated]\nsteps = [\n\
         {{ model = \"hash\", order = 1, stop_if = {{ labels = [1], threshold = 0.0 }} }},\n\
         {{ model = \"nsfw\", order = 2 }},\n]\n",
        pdq_config(dir, 1)
    )
}

#[tokio::test]
async fn a_result_that_cant_be_stored_is_run_again_before_the_item_completes() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| pdq_config(dir, 1)).await;
    // The first write (processing) lands, the result's doesn't.
    gate.fail_call("upsert_model_result", 1, 1);
    let input = upload(&engine, &ppm(7));
    let task = run_to_end(&engine, &storage, input, hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
}

#[tokio::test]
async fn a_result_that_never_stores_fails_the_item_with_an_error_naming_the_model() {
    let (engine, storage, gate, _dir) =
        failing_engine(|dir| format!("[app]\nmax_retries = 0\n{}", pdq_config(dir, 1))).await;
    gate.fail_call("upsert_model_result", 1, 1);
    let input = upload(&engine, &ppm(7));
    let task = run_to_end(&engine, &storage, input, hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    let hash = &item.results["hash"];
    assert_eq!(hash.state, ModelState::Failed, "{task:?}");
    let message = &hash.error.as_ref().unwrap().message;
    assert!(
        message.contains("could not store the result of model 'hash'"),
        "{message}"
    );
}

#[tokio::test]
async fn a_cache_hit_that_cant_be_stored_is_run_again_before_the_item_completes() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| pdq_config(dir, 1)).await;
    let first = upload(&engine, &ppm(7));
    run_to_end(&engine, &storage, first, hash_only()).await;
    // The same bytes again: served from the cache, whose write fails once.
    gate.fail_call("upsert_model_result", 0, 1);
    let again = upload(&engine, &ppm(7));
    let task = run_to_end(&engine, &storage, again, hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    let hash = item.results.get("hash");
    assert_eq!(hash.map(|r| r.state), Some(ModelState::Done), "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
    assert_eq!(cache_hits(&engine), 1, "a hit counts once it is stored");
}

#[tokio::test]
async fn a_url_cache_hit_that_cant_be_stored_runs_the_item_instead_of_completing_it() {
    let (engine, storage, gate, _dir) =
        failing_engine(|dir| format!("[app]\nmax_retries = 0\n{}", pdq_config(dir, 1))).await;
    let output = apollo_domain::ModelOutput::Classification(
        classify_hash_output(&engine, &storage, upload(&engine, &ppm(7))).await,
    );
    // Nothing listens there: run for real, the item fails to fetch.
    let input = Input::Image(apollo_domain::Url {
        main: "http://127.0.0.1:1/a.png".into(),
        fallback: None,
    });
    let key = engine.item_cache_key("hash", Some(&input)).unwrap();
    let Input::Image(url) = &input else {
        unreachable!()
    };
    let content_hash = "cd".repeat(32);
    storage
        .cache_store("t", &content_hash, "hash", &key, &output, Fence::Unchecked)
        .await
        .unwrap();
    storage
        .url_cache_store(
            "t",
            &blake3_hex(url.main.as_bytes()),
            "hash",
            &key,
            &content_hash,
            Fence::Unchecked,
        )
        .await
        .unwrap();

    gate.fail_call("upsert_model_result", 0, 1);
    let task = run_to_end(&engine, &storage, input, hash_only()).await;
    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_ne!(
        item.error.as_ref().map(|e| e.kind),
        Some(ErrorKind::Internal),
        "it failed to fetch, not to store: {task:?}"
    );
}

#[tokio::test]
async fn a_skip_that_cant_be_stored_is_written_again_before_the_pipeline_completes() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| gated_by_hash(dir, 3)).await;
    // `hash` processing and done land, `nsfw` Skipped doesn't.
    gate.fail_call("upsert_model_result", 2, 1);
    let input = upload(&engine, &ppm(7));
    let task = run_to_end(&engine, &storage, input, Run::Pipeline("gated".into())).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    let nsfw = item.results.get("nsfw");
    assert_eq!(nsfw.map(|r| r.state), Some(ModelState::Skipped), "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
}

#[tokio::test]
async fn a_skip_that_never_stores_fails_the_pipeline() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| gated_by_hash(dir, 0)).await;
    gate.fail_call("upsert_model_result", 2, 1);
    let input = upload(&engine, &ppm(7));
    let task = run_to_end(&engine, &storage, input, Run::Pipeline("gated".into())).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    let nsfw = item.results.get("nsfw");
    assert_eq!(nsfw.map(|r| r.state), Some(ModelState::Failed), "{task:?}");
    let message = &item.error.as_ref().unwrap().message;
    assert!(
        message.contains("could not store the result of model 'nsfw'"),
        "{message}"
    );
}

#[tokio::test]
async fn a_scan_checkpoint_that_cant_be_read_retries_the_scan() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let (engine, storage, gate, dir) = failing_engine(|_| pdq_db_config(256)).await;
    engine.blocklist_create("known", "admin").await.unwrap();
    let video = apollo_media::testing::sample_video(dir.path());
    let path = engine.ensure_upload_dir().unwrap().join("clip.mp4");
    std::fs::copy(&video, &path).unwrap();
    // The first read only checks for a checkpoint; the scan's own read fails.
    gate.fail_call("load_samples", 1, 1);
    let input = Input::Bytes {
        path,
        kind: MediaKind::Video,
    };
    let task = run_to_end(&engine, &storage, input, hash_only()).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.retries, 1, "the scan ran without its checkpoint");
}

/// `hash` and `hash2`, two PDQ models on the same list.
fn two_hashes(dir: &std::path::Path, max_retries: u32) -> String {
    format!(
        "[app]\nmax_retries = {max_retries}\n{}\
         [models.hash2]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = 256\nmin_quality = 0\n",
        pdq_config(dir, 1),
        dir.join("list.txt").display()
    )
}

#[tokio::test]
async fn a_pipeline_steps_result_that_cant_be_stored_is_run_again_before_the_pipeline_completes() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| gated_by_hash(dir, 3)).await;
    // `hash` processing lands, its result doesn't.
    gate.fail_call("upsert_model_result", 1, 1);
    let input = upload(&engine, &ppm(7));
    let task = run_to_end(&engine, &storage, input, Run::Pipeline("gated".into())).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    let nsfw = item.results.get("nsfw");
    assert_eq!(nsfw.map(|r| r.state), Some(ModelState::Skipped), "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
}

#[tokio::test]
async fn a_pipeline_steps_result_that_never_stores_fails_the_pipeline_naming_the_model() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| gated_by_hash(dir, 0)).await;
    gate.fail_call("upsert_model_result", 1, 1);
    let input = upload(&engine, &ppm(7));
    let task = run_to_end(&engine, &storage, input, Run::Pipeline("gated".into())).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_eq!(item.retries, 0, "{task:?}");
    let message = &item.error.as_ref().unwrap().message;
    assert!(
        message.contains("could not store the result of model 'hash'"),
        "{message}"
    );
    assert_eq!(item.results["hash"].state, ModelState::Failed, "{task:?}");
}

#[tokio::test]
async fn in_a_parallel_set_only_the_model_whose_result_wasnt_stored_runs_again() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| two_hashes(dir, 3)).await;
    // `hash2` processing lands, its result doesn't; `hash`'s all land.
    gate.fail_results_of("hash2", 1, 1);
    let input = upload(&engine, &ppm(7));
    let run = Run::Models(vec!["hash".into(), "hash2".into()]);
    let task = run_to_end(&engine, &storage, input, run).await;

    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Completed, "{task:?}");
    assert_eq!(item.results["hash"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.results["hash2"].state, ModelState::Done, "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
    // The retry ran `hash2` for real (a result that wasn't stored isn't cached
    // either). `hash`, whose result is cached, would count a hit if it ran again.
    assert_eq!(cache_hits(&engine), 0, "{task:?}");
}

#[tokio::test]
async fn url_cache_hits_count_only_once_all_of_them_are_stored() {
    let (engine, storage, gate, _dir) = failing_engine(|dir| two_hashes(dir, 0)).await;
    let output = apollo_domain::ModelOutput::Classification(
        classify_hash_output(&engine, &storage, upload(&engine, &ppm(7))).await,
    );
    let hits_before = cache_hits(&engine);
    // Nothing listens there: run for real, the item fails to fetch.
    let input = Input::Image(apollo_domain::Url {
        main: "http://127.0.0.1:1/a.png".into(),
        fallback: None,
    });
    let Input::Image(url) = &input else {
        unreachable!()
    };
    let content_hash = "cd".repeat(32);
    for model in ["hash", "hash2"] {
        let key = engine.item_cache_key(model, Some(&input)).unwrap();
        storage
            .cache_store("t", &content_hash, model, &key, &output, Fence::Unchecked)
            .await
            .unwrap();
        storage
            .url_cache_store(
                "t",
                &blake3_hex(url.main.as_bytes()),
                model,
                &key,
                &content_hash,
                Fence::Unchecked,
            )
            .await
            .unwrap();
    }

    // `hash`'s cached result is stored, `hash2`'s isn't.
    gate.fail_results_of("hash2", 0, 1);
    let run = Run::Models(vec!["hash".into(), "hash2".into()]);
    let task = run_to_end(&engine, &storage, input, run).await;
    assert_eq!(task.items[0].state, ItemState::Failed, "{task:?}");
    assert_eq!(
        cache_hits(&engine),
        hits_before,
        "no hit counted for a url cache that wasn't used: {task:?}"
    );
}

// -------------------------------- downloads --------------------------------

/// Listens on 127.0.0.1 and answers nothing. The listener and an image URL on it.
async fn silent_server() -> (tokio::net::TcpListener, Input) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let input = Input::Image(apollo_domain::Url {
        main: format!("http://127.0.0.1:{port}/a.png"),
        fallback: None,
    });
    (listener, input)
}

#[tokio::test]
async fn a_cancel_ends_a_download_at_once_and_frees_its_slot() {
    use tokio::io::AsyncReadExt;
    let (engine, storage, _gate, _dir) = failing_engine(|dir| {
        format!(
            "[limits]\nblock_private_ips = false\n{}",
            pdq_config(dir, 1)
        )
    })
    .await;
    let (listener, input) = silent_server().await;
    let submission = Submission {
        input,
        run: hash_only(),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let (mut socket, _) = listener.accept().await.unwrap();

    engine.cancel(&id).await.unwrap();
    // The connection closes: the download was dropped, not left waiting.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut rest))
        .await
        .expect("the download stopped")
        .ok();
    // The item counts as in flight until it is stored as cancelled.
    in_flight_drops_to_zero(&engine).await;
    let task = wait_terminal(&storage, &id).await;
    assert_eq!(task.items[0].state, ItemState::Cancelled, "{task:?}");
}

#[tokio::test]
async fn a_download_that_times_out_is_retried_then_fails_naming_the_setting() {
    let (engine, storage, _gate, _dir) = failing_engine(|dir| {
        format!(
            "[app]\nmax_retries = 1\n\
             [limits]\nblock_private_ips = false\nconnect_timeout = 0\nread_timeout = 1\n{}",
            pdq_config(dir, 1)
        )
    })
    .await;
    let (_listener, input) = silent_server().await;
    let task = run_to_end(&engine, &storage, input, hash_only()).await;
    let item = &task.items[0];
    assert_eq!(item.state, ItemState::Failed, "{task:?}");
    assert_eq!(item.retries, 1, "{task:?}");
    let message = &item.error.as_ref().unwrap().message;
    assert!(message.contains("[limits].read_timeout"), "{message}");
}
