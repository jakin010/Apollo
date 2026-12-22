//! The engine handle's status: the tasks it holds, its models and their
//! devices, and how long its metrics wait for the database.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::TaskState;
use apollo_domain::model::DeviceSpec;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{BlockedHash, MediaKind};

use crate::dto::BlocklistStatus;
use crate::dto::model_status::ModelStatus;
use crate::error::EngineError;
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::Recorder;
use crate::testing::stalled::Stalled;
use crate::testing::{HeldLoad, ppm, wait_within};

const WAIT: Duration = Duration::from_secs(60);

/// [`CLASSIFY`] and a disabled tiny vit `off`.
fn with_disabled() -> String {
    format!(
        "{CLASSIFY}
        [models.off]
        architecture = \"vit\"
        path = \"{{models}}/vit\"
        id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}
        enabled = false
        "
    )
}

/// The tiny models' folders, holding the database too.
fn tiny() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

fn tiny_config(folders: &TinyFolders, toml: &str) -> Config {
    config_in(folders.dir(), folders.models(), toml)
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

fn model<'a>(models: &'a [ModelStatus], label: &str) -> &'a ModelStatus {
    models.iter().find(|m| m.label == label).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn status_reports_the_tasks_in_flight_and_each_configured_model() {
    let folders = tiny();
    let mut config = tiny_config(&folders, &with_disabled());
    config.app.max_pending = 7;
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let held = HeldLoad::new("vit");
    let engine = engine_with_load_hook(
        Arc::new(config),
        store,
        None,
        "node".into(),
        lifecycle,
        held.hook(),
    );
    let status = engine.status();
    assert_eq!((status.in_flight, status.max_pending), (0, 7));
    let labels: Vec<_> = status.models.iter().map(|m| m.label.as_str()).collect();
    assert_eq!(labels, ["off", "vit"]);
    let off = model(&status.models, "off");
    assert!(!off.enabled && !off.loaded, "{off:?}");
    assert_eq!(off.device, None, "a disabled model has no worker");
    assert!(status.disabled_plans.is_empty());
    assert!(status.restart_required.is_empty());

    // A task waiting for its model's load holds its places.
    let id = classify(&engine).await;
    assert!(wait_within(WAIT, || held.held() == 1).await);
    let status = engine.status();
    assert_eq!(status.in_flight, 1);
    let vit = model(&status.models, "vit");
    assert_eq!((vit.admitted, vit.loaded), (1, false), "{vit:?}");

    held.release();
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let inspect = engine.inspect();
    inspect.idle().await;
    inspect.in_flight_drops_to_zero().await;
    let status = engine.status();
    assert_eq!(status.in_flight, 0);
    let vit = model(&status.models, "vit");
    assert!(vit.enabled && vit.loaded, "{vit:?}");
    assert_eq!((vit.admitted, vit.loads), (0, 1), "{vit:?}");
    assert!(vit.classified >= 1, "{vit:?}");
    engine.shutdown().await;
}

#[tokio::test]
async fn the_metrics_wait_for_the_database_at_most_5_s() {
    for (timeout, limit) in [(30, 5), (0, 5), (5, 5), (1, 1)] {
        let folders = tiny();
        let mut config = tiny_config(&folders, CLASSIFY);
        config.database.timeout = timeout;
        let store = apollo_storage::store::open(&config.database).await.unwrap();
        let (stalled, gate) = Stalled::new(store);
        // With a webhook, so both counts are read.
        let sink = Arc::new(Recorder::default());
        let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink)).unwrap();
        let limit = Duration::from_secs(limit);

        // The database hangs: on a paused clock, the wait ends at the limit.
        gate.shut();
        tokio::time::pause();
        let at = tokio::time::Instant::now();
        let text = engine.metrics_text().await;
        let waited = at.elapsed();
        assert!(
            waited >= limit && waited < limit + Duration::from_millis(100),
            "[database].timeout = {timeout}: waited {waited:?}"
        );
        assert!(
            text.lines().any(|l| l == "apollo_metrics_database_ok 0"),
            "{text}"
        );
        // The status reads no database.
        assert_eq!(engine.status().in_flight, 0);
        tokio::time::resume();
        gate.open();
        engine.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn status_shows_the_configured_app_device_and_each_model_s_resolved_one() {
    let folders = tiny();
    let toml = format!("[app]\ndevice = \"cpu\"\n{}", with_disabled());
    let engine = Fixture::engine(tiny_config(&folders, &toml), None)
        .await
        .unwrap();
    let status = engine.status();
    assert_eq!(status.device, DeviceSpec::Cpu);
    assert_eq!(model(&status.models, "vit").device, Some(DeviceSpec::Cpu));
    assert_eq!(model(&status.models, "off").device, None);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_device_that_cannot_open_fails_the_engine_build() {
    let folders = tiny();
    let toml = format!("[app]\ndevice = \"cuda:7\"\n{CLASSIFY}");
    let Err(error) = Fixture::engine(tiny_config(&folders, &toml), None).await else {
        panic!("an engine on `cuda:7` was built");
    };
    let EngineError::Config(message) = &error else {
        panic!("expected a config error, got {error}");
    };
    assert!(
        message.starts_with("model `vit`: device `cuda:7` from `[app].device` "),
        "{message}"
    );
}

/// A `pdq` model `hash` matching against the database list `known`, which
/// no poll syncs during a test.
const DATABASE_LIST: &str = r#"
[blocklist]
poll_secs = 3600

[models.hash]
architecture = "pdq"
hash_source = "database"
list = "known"
categories = { 1 = "known" }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn status_shows_each_list_s_copy_its_version_in_the_database_and_its_failed_syncs() {
    let folders = tiny();
    let config = tiny_config(&folders, DATABASE_LIST);
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), Arc::clone(&store), None).unwrap();
    let known = |version, entries, stored_version, sync_failures| {
        vec![BlocklistStatus {
            list: "known".to_string(),
            version,
            entries,
            stored_version,
            sync_failures,
        }]
    };

    // Not in the database: the load fails and leaves no copy.
    engine.load_blocklists().await.unwrap();
    assert_eq!(engine.status().blocklists, known(None, 0, None, 1));
    assert_eq!(
        engine.status_with_stored().await.blocklists,
        known(None, 0, None, 1)
    );

    // Made by another writer: in the database, not yet copied here. Only
    // the status that reads the database sees it.
    store.blocklist_create("known").await.unwrap();
    assert_eq!(
        engine.status_with_stored().await.blocklists,
        known(None, 0, Some(0), 1)
    );
    assert_eq!(engine.status().blocklists, known(None, 0, None, 1));

    // Loaded, then written through this instance.
    engine.load_blocklists().await.unwrap();
    let hash = "f".repeat(64);
    let entry = BlockedHash {
        hash,
        category: 1,
        reference: None,
    };
    engine
        .blocklist_add("known", vec![entry], "admin")
        .await
        .unwrap();
    assert_eq!(
        engine.status_with_stored().await.blocklists,
        known(Some(1), 1, Some(1), 1)
    );
    engine.shutdown().await;
}
