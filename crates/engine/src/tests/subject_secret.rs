//! The subject secret of the engine handle: which configs need one, how
//! instances on one database agree on it, and what a reload checks.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::StorageError;
use apollo_storage::store::Storage;
use tracing::Level;

use crate::blocklist::Blocklists;
use crate::error::EngineError;
use crate::judge::{JudgeState, SecretWatch};
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, JUDGED, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::store::Scratch;
use crate::testing::{
    Logs, Stalled, WAIT, offline_engine_with_secret, plant_judge, ppm, secret, wait_within,
};

const NEEDS_SECRET: &str =
    "judge `profiles` needs a subject secret: set `[privacy].subject_key_secret_file`";
const UNREAD: &str = "the subject secret hasn't been compared with the database yet";

/// The key a reload keeps and reports.
const FILE_KEY: &str = "privacy.subject_key_secret_file";

/// Seconds. Its third, which is how often the stored id is read, is long
/// enough for a loaded machine.
const LEASE: u32 = 6;

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models in `folders`, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config.database.lease_secs = LEASE;
    config
}

/// The serving engine `node` over `config` on `store`.
fn start(
    config: Config, store: Arc<dyn Storage>, node: &str, secret: Option<SubjectSecret>,
) -> Result<Engine, EngineError> {
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    offline_engine_with_secret(
        Arc::new(config),
        store,
        None,
        node.into(),
        lifecycle,
        secret,
    )
}

/// The state of the judge `profiles`, whose policy uses no blocklist.
fn state(engine: &Engine) -> JudgeState {
    let judge = engine.live().judges.get(&"profiles".parse().unwrap());
    let watch = engine.secret_watch().unwrap();
    judge.unwrap().state(Some(watch), &Blocklists::default())
}

/// The state of a judge whose instance has `ours`, on a database that
/// remembers `stored`.
fn differs(ours: &SubjectSecret, stored: &SubjectSecret) -> JudgeState {
    JudgeState::Unavailable(format!(
        "the subject secret (key id `{}`) isn't the one the database remembers (key id `{}`); \
         run `apollo accept-secret` to accept it",
        ours.id().as_str(),
        stored.id().as_str()
    ))
}

fn config_error<T>(result: Result<T, EngineError>) -> String {
    match result {
        Err(EngineError::Config(message)) => message,
        Err(other) => panic!("not a config error: {other}"),
        Ok(_) => panic!("the config was not refused"),
    }
}

/// Runs a Classify of an image to its end.
async fn classify(engine: &Engine) -> TaskState {
    let upload = engine.uploads().stage(MediaKind::Image, ppm(8, 8, 1));
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload.await.unwrap()),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: Default::default(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    engine.inspect().finished(&id).await.state
}

#[tokio::test]
async fn judges_without_a_secret_are_refused_and_other_configs_need_none() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let judged = config(&folders, &scratch, JUDGED);
    let refused = start(judged.clone(), scratch.store(), "node", None);
    assert_eq!(config_error(refused), NEEDS_SECRET);
    let refused = Engine::new(Arc::new(judged), scratch.store(), None);
    assert_eq!(config_error(refused), NEEDS_SECRET);

    let plain = config(&folders, &scratch, CLASSIFY);
    let engine = start(plain, scratch.store(), "node", None).unwrap();
    assert!(engine.secret_watch().is_none());
    assert_eq!(classify(&engine).await, TaskState::Completed);
    assert_eq!(scratch.store().secret_id().await.unwrap(), None);
}

#[tokio::test]
async fn a_secret_without_judges_is_published_and_watched_until_the_engine_stops() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    for end in ["shutdown", "drop"] {
        let plain = config(&folders, &scratch, CLASSIFY);
        let engine = start(plain, scratch.store(), "node", Some(secret("1"))).unwrap();
        let watch = Arc::downgrade(engine.secret_watch().unwrap());
        let compared = || watch.upgrade().is_some_and(|w| w.problem().is_none());
        assert!(wait_within(WAIT, compared).await, "{end}");
        let stored = scratch.store().secret_id().await.unwrap();
        assert_eq!(stored.as_ref(), Some(secret("1").id()));

        if end == "shutdown" {
            engine.shutdown().await;
            let other = secret("2");
            let store = scratch.store();
            store.replace_secret_id(other.id(), "n").await.unwrap();
            // Longer than the loop waits between two reads.
            tokio::time::sleep(Duration::from_secs(LEASE.into()) / 2).await;
            assert!(compared(), "{end}: the loop goes on");
            store
                .replace_secret_id(secret("1").id(), "n")
                .await
                .unwrap();
        }
        drop(engine);
        let ended = wait_within(WAIT, || watch.strong_count() == 0).await;
        assert!(ended, "{end}: something still holds the watch");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn instances_judge_only_under_the_secret_the_database_remembers() {
    let folders = folders();
    let (old, new) = (secret("1"), secret("2"));
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let instance = |node: &str, secret: &SubjectSecret| {
            let config = config(&folders, scratch, JUDGED);
            start(config, scratch.store(), node, Some(secret.clone())).unwrap()
        };
        // Both on an empty database at once.
        let (a, b) = (instance("a", &old), instance("b", &old));
        let ready = || [&a, &b].iter().all(|e| state(e) == JudgeState::Ready);
        assert!(wait_within(WAIT, ready).await, "{name}");
        assert_eq!(store.secret_id().await.unwrap().as_ref(), Some(old.id()));

        let c = instance("c", &new);
        let refused = || state(&c) == differs(&new, &old);
        assert!(wait_within(WAIT, refused).await, "{name}: {:?}", state(&c));
        assert_eq!(classify(&c).await, TaskState::Completed, "{name}");
        assert_eq!(store.secret_id().await.unwrap().as_ref(), Some(old.id()));

        // As `apollo accept-secret` does. The reads come every third of a
        // lease; the rest of the lease is room for a busy machine.
        store.replace_secret_id(new.id(), "n").await.unwrap();
        let swapped = || {
            state(&c) == JudgeState::Ready
                && [&a, &b].iter().all(|e| state(e) == differs(&old, &new))
        };
        let limit = Duration::from_secs(LEASE.into()) * 2 / 3;
        assert!(wait_within(limit, swapped).await, "{name}");
        for engine in [a, b, c] {
            engine.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_failed_read_keeps_the_last_answer_and_is_logged_once() {
    let (logs, _guard) = Logs::capture(Level::INFO);
    let failures = || logs.lines("could not read the key id").len();
    let (ours, theirs) = (secret("1"), secret("2"));
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    // A held read fails after this long; one that goes through takes less.
    let limit = Duration::from_secs(1);
    let watch = SecretWatch::new(ours.id().clone(), Arc::new(store), "node", limit);
    let fails = async || {
        gate.hold_call("secret_id");
        for _ in 0..2 {
            let error = watch.refresh().await.unwrap_err();
            assert!(matches!(error, StorageError::Timeout(_)), "{error}");
        }
        gate.release_call();
    };

    fails().await;
    assert_eq!(watch.problem().as_deref(), Some(UNREAD));
    assert_eq!(failures(), 1);

    assert!(watch.refresh().await.unwrap());
    fails().await;
    assert_eq!(watch.problem(), None);
    assert_eq!(failures(), 2);

    let store = scratch.store();
    store.replace_secret_id(theirs.id(), "n").await.unwrap();
    assert!(!watch.refresh().await.unwrap());
    fails().await;
    let problem = watch.problem().map(JudgeState::Unavailable);
    assert_eq!(problem, Some(differs(&ours, &theirs)));
}

#[tokio::test]
async fn a_judge_waits_for_the_first_answer_of_the_database() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    gate.hold_call("publish_secret_id");
    let judged = config(&folders, &scratch, JUDGED);
    let engine = start(judged, Arc::new(store), "node", Some(secret("1"))).unwrap();
    // Tasks don't wait for it.
    assert_eq!(classify(&engine).await, TaskState::Completed);
    assert_eq!(state(&engine), JudgeState::Unavailable(UNREAD.into()));
    gate.release_call();
    let ready = wait_within(WAIT, || state(&engine) == JudgeState::Ready).await;
    assert!(ready, "{:?}", state(&engine));
}

/// Writes `content` as `name` in `dir`: its path.
fn file(dir: &Path, name: &str, content: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn a_reload_checks_the_secret_file_the_next_start_would_read() {
    let (folders, dir) = (folders(), tempfile::tempdir().unwrap());
    let scratch = Scratch::sqlite().await;
    let first = file(dir.path(), "first", &"1".repeat(32));
    let second = file(dir.path(), "second", &"2".repeat(32));
    let short = file(dir.path(), "short", "too short");
    let gone = dir.path().join("gone").to_string_lossy().into_owned();
    let naming = |toml: &str, file: Option<&str>| {
        let mut config = config(&folders, &scratch, toml);
        config.privacy.subject_key_secret_file = file.map(str::to_string);
        config
    };
    let running = naming(JUDGED, Some(&first));
    let engine = start(running.clone(), scratch.store(), "node", Some(secret("1"))).unwrap();
    let generation = engine.config_generation().0;

    let names_file = |path: &str| format!("{FILE_KEY} `{path}`: ");
    for (toml, file, message) in [
        (JUDGED, Some(&gone), names_file(&gone)),
        (JUDGED, Some(&short), names_file(&short)),
        (JUDGED, None, NEEDS_SECRET.to_string()),
        (CLASSIFY, Some(&gone), names_file(&gone)),
    ] {
        let submitted = naming(toml, file.map(String::as_str));
        let error = config_error(engine.reload(submitted).await);
        assert!(error.starts_with(&message), "{error}");
        assert_eq!(engine.config_generation().0, generation);
        assert_eq!(*engine.config(), running);
    }

    // One the next start can use: kept back, and the running secret stays.
    let report = engine.reload(naming(JUDGED, Some(&second))).await.unwrap();
    assert_eq!(report.restart_required, [FILE_KEY]);
    assert_eq!(engine.config().privacy, running.privacy);
    let ready = wait_within(WAIT, || state(&engine) == JudgeState::Ready).await;
    assert!(ready, "{:?}", state(&engine));

    // Without judges the next start needs none.
    let mut plain = naming(JUDGED, None);
    plain.judges.clear();
    let report = engine.reload(plain).await.unwrap();
    assert!(report.restart_required.iter().any(|key| key == FILE_KEY));

    // The file is checked also when its name stays.
    std::fs::remove_file(&first).unwrap();
    let error = config_error(engine.reload(running).await);
    assert!(error.starts_with(&names_file(&first)), "{error}");
}

#[tokio::test]
async fn an_engine_whose_secret_came_from_no_file_reloads_without_one() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let judged = config(&folders, &scratch, JUDGED);
    let secret = Some(SubjectSecret::for_try());
    let engine = start(judged.clone(), scratch.store(), "node", secret).unwrap();
    let report = engine.reload(judged).await.unwrap();
    assert_eq!(report.restart_required, Vec::<String>::new());
}

#[tokio::test]
async fn no_log_line_error_or_debug_output_holds_the_secret() {
    const MARKER: &str = "marker-of-the-secret";
    let (logs, _guard) = Logs::capture(Level::TRACE);
    let (folders, dir) = (folders(), tempfile::tempdir().unwrap());
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    store
        .publish_secret_id(secret("1").id(), "n")
        .await
        .unwrap();
    let long = file(dir.path(), "long", &MARKER.repeat(2));
    let short = file(dir.path(), "short", MARKER);
    let mut judged = config(&folders, &scratch, JUDGED);
    judged.privacy.subject_key_secret_file = Some(long);
    let read = judged.privacy.subject_secret().unwrap().unwrap();
    let mut shown = vec![format!("{read:?}")];

    let engine = start(judged.clone(), store, "node", Some(read.secret.clone())).unwrap();
    let another = differs(&read.secret, &secret("1"));
    assert!(wait_within(WAIT, || state(&engine) == another).await);
    shown.push(format!("{another:?}"));
    engine.reload(judged.clone()).await.unwrap();
    judged.privacy.subject_key_secret_file = Some(short);
    let error = engine.reload(judged).await.unwrap_err();
    shown.push(format!("{error} {error:?}"));

    assert!(
        !logs
            .lines("isn't the one the database remembers")
            .is_empty()
    );
    assert_eq!(logs.lines(MARKER), Vec::<String>::new());
    assert!(!shown.concat().contains(MARKER), "{shown:?}");
}

#[tokio::test]
async fn an_engine_takes_a_judges_task_over_once_the_database_accepts_its_secret() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (old, new) = (secret("1"), secret("2"));
    store.publish_secret_id(old.id(), "n").await.unwrap();
    let judged = config(&folders, &scratch, JUDGED);
    let engine = start(judged, scratch.store(), "node", Some(new.clone())).unwrap();
    assert_eq!(engine.recover().await.unwrap(), 0);
    plant_judge(&*store, "judged", Some("profiles"), "policy-1", None).await;

    // Longer than between two passes.
    tokio::time::sleep(Duration::from_secs(LEASE.into()) / 2).await;
    assert_eq!(scratch.lease("judged").await.0, None);
    store.replace_secret_id(new.id(), "n").await.unwrap();
    engine.inspect().finished("judged").await;
    engine.shutdown().await;
}
