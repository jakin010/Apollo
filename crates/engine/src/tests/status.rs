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
use apollo_domain::{BlockedHash, Label, MediaKind};
use apollo_policy::Policy;

use super::judge::{POLICY, judge_as, setup, started};
use crate::dto::model_status::ModelStatus;
use crate::dto::{BlocklistStatus, JudgeStatus};
use crate::error::EngineError;
use crate::judge::JudgeState;
use crate::lifecycle::{Engine, Lifecycle};
use crate::live::LabelState;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, JUDGED, config_in, policy_with};
use crate::testing::fixture::Fixture;
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::Recorder;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{HeldLoad, judging, ppm, secret, wait_within};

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

/// Added to [`JUDGED`]: judges on models whose labels come from a repo, one on
/// a database list, and a plan that every policy here has a warning about.
const MORE_JUDGES: &str = r#"
    [blocklist]
    poll_secs = 3600

    [models.late]
    architecture = "vit"
    repo = "test/late"
    [models.renamed]
    architecture = "vit"
    repo = "test/renamed"
    [models.hash]
    architecture = "pdq"
    hash_source = "database"
    list = "known"
    emit_hashes = true
    categories = { 1 = "known" }
    max_distance = 31
    [models.first]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.gated.stages]]
    steps = [{ model = "first", stop_if = { labels = [1], threshold = 0.7 } }]
    [[plans.gated.stages]]
    steps = [{ model = "vit" }]

    [judges.waiting]
    policy = "waiting.toml"
    [judges.failed]
    policy = "failed.toml"
    [judges.listed]
    policy = "listed.toml"
"#;

fn judge<'a>(judges: &'a [JudgeStatus], name: &str) -> &'a JudgeStatus {
    judges.iter().find(|j| j.name == name).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn status_shows_each_judge_s_state_reason_revision_and_warnings() {
    let folders = tiny();
    let mut config = tiny_config(&folders, &format!("{JUDGED}{MORE_JUDGES}"));
    let nsfw_of = |model: &str| {
        policy_with(
            "model = \"vit\", label = \"nsfw\"",
            &format!("model = \"{model}\", label = \"nsfw\""),
        )
    };
    let with_hash = policy_with(
        "require = [{ model = \"vit\" }]",
        "require = [{ model = \"vit\" }, { model = \"hash\" }]",
    );
    for (name, policy) in [
        ("waiting", nsfw_of("late")),
        ("failed", nsfw_of("renamed")),
        ("listed", with_hash),
    ] {
        config.judges.get_mut(name).unwrap().set_policy_text(policy);
    }
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let engine = judging(config.clone(), Arc::clone(&store), secret("1"));
    let ready = || judge(&engine.status().judges, "profiles").state == JudgeState::Ready;
    assert!(wait_within(WAIT, ready).await);
    let labels = Label::indexed(&["normal".to_string(), "nude".to_string()]);
    engine
        .live()
        .labels
        .set_repo_state("test/renamed", "main", &LabelState::Known(labels));

    let judges = engine.status().judges;
    assert_eq!(engine.status_with_stored().await.judges, judges);
    let shown: Vec<_> = judges
        .iter()
        .map(|j| (j.name.as_str(), j.state.clone()))
        .collect();
    let unavailable = |reason: &str| JudgeState::Unavailable(reason.into());
    assert_eq!(
        shown,
        [
            (
                "failed",
                unavailable(
                    "failed.toml: sets[0].labels[0].evidence[0].label: model `renamed` has no \
                     label `nsfw`"
                )
            ),
            ("listed", unavailable("blocklist `known` isn't loaded")),
            ("profiles", JudgeState::Ready),
            (
                "waiting",
                unavailable("the policy waits for the labels of `late`")
            ),
        ]
    );
    for status in &judges {
        let live = engine.live();
        let running = live.judges.get(&status.name.parse().unwrap()).unwrap();
        let revision = running.policy().map(Policy::revision);
        assert_eq!(status.policy_revision, revision, "{}", status.name);
        let compiled = matches!(status.name.as_str(), "listed" | "profiles");
        assert_eq!(status.policy_revision.is_some(), compiled, "{status:?}");
        assert_eq!(status.warnings.len(), usize::from(compiled), "{status:?}");
    }
    let warning = &judge(&judges, "profiles").warnings[0];
    assert!(warning.contains("plan `gated` can stop"), "{warning}");

    // Another secret comes before every other reason.
    let other = judging(config, store, secret("2"));
    let differs = unavailable(&format!(
        "the subject secret (key id `{}`) isn't the one the database remembers (key id `{}`); \
         run `apollo accept-secret` to accept it",
        secret("2").id().as_str(),
        secret("1").id().as_str()
    ));
    let refused = || {
        let judges = other.status().judges;
        judges.len() == 4 && judges.iter().all(|j| j.state == differs)
    };
    assert!(wait_within(WAIT, refused).await, "{:?}", other.status());
    engine.shutdown().await;
    other.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_s_revision_changes_with_its_policy() {
    let folders = tiny();
    let mut config = tiny_config(&folders, JUDGED);
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let engine = judging(config.clone(), store, secret("1"));
    let revision = || {
        judge(&engine.status().judges, "profiles")
            .policy_revision
            .clone()
    };
    let before = revision();
    assert!(before.is_some());
    engine.reload(config.clone()).await.unwrap();
    assert_eq!(revision(), before);

    let profiles = config.judges.get_mut("profiles").unwrap();
    profiles.set_policy_text(policy_with("severity = 50", "severity = 55"));
    engine.reload(config).await.unwrap();
    assert!(revision().is_some());
    assert_ne!(revision(), before);
    engine.shutdown().await;
}

/// Waits until `engine`'s status shows `unfinished` tasks of the judge
/// `profiles` and a load sample the same judges, and asserts that they and the
/// metrics count `[queued, running, done, failed, cancelled, deadline misses]`
/// for it.
async fn agree_on(engine: &Engine, unfinished: usize, counts: [u64; 6]) {
    let judges = || engine.status().judges;
    let sampled = || {
        let judges = judges();
        judge(&judges, "profiles").unfinished == unfinished
            && engine.lifecycle().load().judges == judges
    };
    assert!(
        wait_within(WAIT, sampled).await,
        "{:?}, sampled {:?}",
        judges(),
        engine.lifecycle().load().judges
    );
    let judges = judges();
    let j = judge(&judges, "profiles");
    let (queued, running) = (j.queued as u64, j.running as u64);
    assert_eq!(
        [
            queued, running, j.done, j.failed, j.cancelled, j.deadline_misses
        ],
        counts
    );
    let text = engine.metrics_text().await;
    for (series, count) in [
        r#"apollo_judge_queued{judge="profiles"}"#,
        r#"apollo_judge_running{judge="profiles"}"#,
        r#"apollo_judgements_total{judge="profiles",outcome="done"}"#,
        r#"apollo_judgements_total{judge="profiles",outcome="failed"}"#,
        r#"apollo_judgements_total{judge="profiles",outcome="cancelled"}"#,
        r#"apollo_judge_deadline_misses_total{judge="profiles"}"#,
    ]
    .into_iter()
    .zip(counts)
    {
        let line = format!("{series} {count}");
        assert!(text.lines().any(|l| l == line), "no {line} in\n{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_the_metrics_and_the_load_agree_on_a_judge_s_counts() {
    let (_folders, config) = setup(POLICY);
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let engine = started(&config, Arc::new(store), secret("1")).await;
    engine.recover().await.unwrap();
    let done = judge_as(&engine, "done", &[], None).await;
    engine.inspect().finished(&done).await;
    engine.inspect().idle().await;
    agree_on(&engine, 0, [0, 0, 1, 0, 0, 0]).await;

    // Held at its first read, a task doesn't wait and isn't judged yet.
    gate.hold_call("results");
    let late = judge_as(&engine, "late", &[], Some(1)).await;
    engine.inspect().finished(&late).await;
    engine.inspect().idle().await;
    let held = judge_as(&engine, "held", &[], None).await;
    agree_on(&engine, 1, [0, 0, 1, 1, 0, 1]).await;

    gate.release_call();
    engine.inspect().finished(&held).await;
    engine.inspect().idle().await;
    agree_on(&engine, 0, [0, 0, 2, 1, 0, 1]).await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_config_without_judges_shows_none() {
    let folders = tiny();
    let engine = Fixture::engine(tiny_config(&folders, CLASSIFY), None)
        .await
        .unwrap();
    assert_eq!(engine.status().judges, []);
    engine.shutdown().await;
}
