//! The hourly pass: retention and cache purges on the new store, and the
//! upload sweeps.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use apollo_config::{CacheConfig, Config};
use apollo_domain::SystemTimeExt;
use apollo_domain::task::{RunProfile, Task, TaskKind, TaskState};
use apollo_domain::value::{TextOutput, Value};
use apollo_domain::{Input, MediaKind, Url};
use apollo_storage::dto::{Node, NodeKind, TaskInput};
use apollo_storage::store::Storage;
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{Delivery, Fence, Finished};

use super::super::maintenance::cutoff_before;
use super::super::{Maintenance, UploadSweep};
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::until;
use crate::uploads::Uploads;

const HOUR: i64 = 3600;

/// The name of the main under test.
const NODE: &str = "node-a";

fn now() -> i64 {
    SystemTime::now().unix_secs()
}

/// A maintenance of `store` under `config`, sweeping `uploads`.
fn maintenance(store: Arc<dyn Storage>, config: Config, uploads: &Path) -> Maintenance {
    let config = Arc::new(config);
    Maintenance::new(
        store,
        move || Arc::clone(&config),
        UploadSweep::new(Uploads::new(uploads.to_path_buf()), NODE),
    )
}

fn config(edit: impl FnOnce(&mut Config)) -> Config {
    let mut config: Config = "".parse().unwrap();
    edit(&mut config);
    config
}

/// Stores the unfinished task `id` reading `input`, tied to [`NODE`].
async fn create(store: &dyn Storage, id: &str, input: Input) {
    create_tied(store, id, input, Some(NODE)).await;
}

async fn create_tied(store: &dyn Storage, id: &str, input: Input, main: Option<&str>) {
    let task = Task::new(id, TaskKind::Classify, "rev", RunProfile::Normal, None);
    let input = TaskInput::new(input);
    store
        .plant_task(&task, &input, None, None, main)
        .await
        .unwrap();
}

async fn finish(store: &dyn Storage, id: &str) {
    assert_eq!(
        store
            .finish_plain(
                id,
                TaskState::Completed,
                Some(0),
                Fence::Unchecked,
                Delivery::Off
            )
            .await,
        Finished::Written
    );
}

/// [`create`], held by [`NODE`].
async fn create_held(store: &dyn Storage, id: &str, input: Input) {
    let lease = PlantedLease {
        token: id,
        node: NODE,
        process: "p1",
        ttl: Duration::from_secs(60),
    };
    let task = Task::new(id, TaskKind::Classify, "rev", RunProfile::Normal, None);
    let input = TaskInput::new(input);
    store
        .plant_task(&task, &input, None, Some(&lease), Some(NODE))
        .await
        .unwrap();
}

/// An upload file `name` in `dir`, last written `age` ago.
fn upload(dir: &Path, name: &str, age: Duration) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, b"bytes").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
    path
}

fn bytes(path: &Path) -> Input {
    Input::Bytes {
        path: path.to_path_buf(),
        kind: MediaKind::Image,
    }
}

const OLD: Duration = Duration::from_secs(2 * 3600);
const YOUNG: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_pass_purges_the_tasks_finished_longer_than_the_retention_ago() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let uploads = tempfile::tempdir().unwrap();
        create(store.as_ref(), "finished", Input::Text("a".into())).await;
        finish(store.as_ref(), "finished").await;
        create(store.as_ref(), "unfinished", Input::Text("b".into())).await;

        // Without a retention nothing goes, however old.
        let keeping = maintenance(Arc::clone(&store), config(|_| {}), uploads.path());
        keeping.pass(now() + 1000 * HOUR, false).await;
        assert!(store.get_task("finished").await.unwrap().is_some());

        let config = config(|c| c.database.retention = Some("1h".into()));
        let purging = maintenance(Arc::clone(&store), config, uploads.path());
        // Within the window: kept.
        purging.pass(now(), false).await;
        assert!(
            store.get_task("finished").await.unwrap().is_some(),
            "{}",
            scratch.name()
        );

        // Past it: purged, and the unfinished task stays.
        purging.pass(now() + 2 * HOUR, false).await;
        assert!(store.get_task("finished").await.unwrap().is_none());
        assert!(store.get_task("unfinished").await.unwrap().is_some());
    })
    .await;
}

#[tokio::test]
async fn a_retention_that_does_not_parse_purges_nothing() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let uploads = tempfile::tempdir().unwrap();
    create(store.as_ref(), "finished", Input::Text("a".into())).await;
    finish(store.as_ref(), "finished").await;
    let config = config(|c| c.database.retention = Some("a while".into()));

    maintenance(Arc::clone(&store), config, uploads.path())
        .pass(now() + 1000 * HOUR, false)
        .await;
    assert!(store.get_task("finished").await.unwrap().is_some());
}

#[tokio::test]
async fn a_pass_purges_the_cache_past_its_ttl_only_while_the_cache_is_on() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let uploads = tempfile::tempdir().unwrap();
        let output = Value::Text(TextOutput::still("cached"));
        store
            .cache_store("t", "content", "ocr", "sr1", &output, Fence::Unchecked)
            .await
            .unwrap();
        let cached = async || {
            store
                .cache_lookup("content", "ocr", "sr1", 0)
                .await
                .unwrap()
                .is_some()
        };
        let cache =
            |enabled, ttl_secs| config(|c| c.cache = Some(CacheConfig { enabled, ttl_secs }));

        // Off, or on without a TTL: kept.
        for config in [cache(false, Some(60)), cache(true, None)] {
            maintenance(Arc::clone(&store), config, uploads.path())
                .pass(now() + HOUR, false)
                .await;
            assert!(cached().await, "{}", scratch.name());
        }
        // Within the TTL: kept; past it: purged.
        let purging = maintenance(Arc::clone(&store), cache(true, Some(60)), uploads.path());
        purging.pass(now(), false).await;
        assert!(cached().await);
        purging.pass(now() + HOUR, false).await;
        assert!(!cached().await, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn the_first_pass_removes_the_old_uploads_no_unfinished_task_reads() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let dir = tempfile::tempdir().unwrap();
        let read = upload(dir.path(), "read", OLD);
        let done = upload(dir.path(), "done", OLD);
        let orphan = upload(dir.path(), "orphan", OLD);
        let arriving = upload(dir.path(), "arriving", YOUNG);
        create(store.as_ref(), "running", bytes(&read)).await;
        create(store.as_ref(), "finished", bytes(&done)).await;
        finish(store.as_ref(), "finished").await;

        maintenance(Arc::clone(&store), config(|_| {}), dir.path())
            .pass(now(), true)
            .await;
        assert!(
            read.exists(),
            "{}: an unfinished task reads it",
            scratch.name()
        );
        assert!(arriving.exists(), "a young one may still be arriving");
        assert!(!done.exists(), "its task finished");
        assert!(!orphan.exists(), "no task reads it");
    })
    .await;
}

#[tokio::test]
async fn a_later_pass_removes_only_the_uploads_it_saw_a_task_of_its_own_read() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let dir = tempfile::tempdir().unwrap();
        let ending = upload(dir.path(), "ending", OLD);
        let running = upload(dir.path(), "running", OLD);
        create(store.as_ref(), "ending", bytes(&ending)).await;
        create(store.as_ref(), "running", bytes(&running)).await;
        let maintenance = maintenance(Arc::clone(&store), config(|_| {}), dir.path());
        maintenance.pass(now(), true).await;

        // A task stored since: its upload is noted at the next pass.
        let later = upload(dir.path(), "later", OLD);
        create(store.as_ref(), "later", bytes(&later)).await;
        maintenance.pass(now(), false).await;
        // An old file of a server with another database sharing the folder.
        let foreign = upload(dir.path(), "foreign", OLD);
        finish(store.as_ref(), "ending").await;
        finish(store.as_ref(), "later").await;

        maintenance.pass(now(), false).await;
        assert!(!ending.exists(), "{}: its task finished", scratch.name());
        assert!(!later.exists(), "its task finished");
        assert!(running.exists(), "an unfinished task reads it");
        assert!(foreign.exists(), "never read by a task of this database");
    })
    .await;
}

#[tokio::test]
async fn the_store_names_the_uploads_that_the_sweep_finds_for_a_node_with_its_own_database() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let dir = tempfile::tempdir().unwrap();
        let image = |main: PathBuf| {
            Input::Image(Url {
                main: main.to_string_lossy().into_owned(),
                fallback: None,
            })
        };
        let lease = PlantedLease {
            token: "claim-1",
            node: "node-a",
            process: "p1",
            ttl: Duration::from_secs(60),
        };
        // As a submit ties them: whatever reads this server's disk.
        for (id, input, lease, pin) in [
            ("waits", bytes(&dir.path().join("a")), None, true),
            ("runs", bytes(&dir.path().join("b")), Some(&lease), true),
            ("ended", bytes(&dir.path().join("c")), None, true),
            ("local", image(dir.path().join("d")), None, true),
            ("text", Input::Text("t".into()), None, false),
        ] {
            let task = Task::new(id, TaskKind::Classify, "rev", RunProfile::Normal, None);
            let pin = pin.then_some("node-a");
            store
                .plant_task(&task, &TaskInput::new(input), None, lease, pin)
                .await
                .unwrap();
        }
        finish(store.as_ref(), "ended").await;

        let uploads = Uploads::new(dir.path().to_path_buf());
        let sweep = UploadSweep::new(uploads.clone(), NODE);
        sweep.sweep_own(store.as_ref()).await;
        let found = uploads.known().clone();
        assert_eq!(found.len(), 2, "{}", scratch.name());
        let named = store.uploads_of("node-a").await.unwrap();
        assert_eq!(named.len(), 2, "{}", scratch.name());
        assert_eq!(HashSet::from_iter(named), found, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn the_sweep_keeps_the_uploads_of_unfinished_tasks_and_of_other_mains() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let name = scratch.name();
        // Two mains share the folder.
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| upload(dir.path(), name, OLD);
        let (waits, held, ended) = (file("waits"), file("held"), file("ended"));
        let (others, others_ended) = (file("others"), file("others-ended"));
        let orphan = file("orphan");
        for (id, path) in [("waits", &waits), ("ended", &ended)] {
            create(store.as_ref(), id, bytes(path)).await;
        }
        create_held(store.as_ref(), "held", bytes(&held)).await;
        for (id, path) in [("others", &others), ("others-ended", &others_ended)] {
            create_tied(store.as_ref(), id, bytes(path), Some("node-b")).await;
        }
        // An update of an old database can leave a task without a tie.
        let untied = file("untied");
        create_tied(store.as_ref(), "untied", bytes(&untied), None).await;

        // The start's sweep keeps what any unfinished task reads.
        let (watched, gate) = Stalled::new(Arc::clone(&store));
        let maintenance = maintenance(Arc::new(watched), config(|_| {}), dir.path());
        maintenance.pass(now(), true).await;
        assert!(!orphan.exists(), "{name}: no task reads it");
        for path in [&waits, &held, &ended, &others, &others_ended, &untied] {
            assert!(path.exists(), "{name}: {}", path.display());
        }

        // The hourly one removes only what a task of its own has read.
        finish(store.as_ref(), "ended").await;
        finish(store.as_ref(), "others-ended").await;
        let before = gate.lines().len();
        maintenance.pass(now(), false).await;
        assert!(!ended.exists(), "{name}: its task finished");
        for path in [&waits, &held, &others, &others_ended, &untied] {
            assert!(path.exists(), "{name}: {}", path.display());
        }
        // One read, of its own uploads: no list of tasks and no input.
        let calls = gate.lines()[before..].to_vec();
        for call in ["list_tasks", "task_input", "unfinished_uploads"] {
            assert!(!calls.iter().any(|line| line == call), "{name}: {calls:?}");
        }
        let reads = calls.iter().filter(|line| *line == "uploads_of");
        assert_eq!(reads.count(), 1, "{name}: {calls:?}");
    })
    .await;
}

#[tokio::test]
async fn a_sweep_removes_nothing_when_the_uploads_that_are_read_cant_be_named() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let dir = tempfile::tempdir().unwrap();
    let ended = upload(dir.path(), "ended", OLD);
    create(store.as_ref(), "ended", bytes(&ended)).await;
    let (failing, gate) = Stalled::new(Arc::clone(&store));
    let maintenance = maintenance(Arc::new(failing), config(|_| {}), dir.path());
    maintenance.pass(now(), false).await;
    finish(store.as_ref(), "ended").await;
    let orphan = upload(dir.path(), "orphan", OLD);

    for (call, sweep_all) in [
        ("uploads_of", false),
        ("uploads_of", true),
        ("unfinished_uploads", true),
    ] {
        gate.fail_call(call, 0, 1);
        maintenance.pass(now(), sweep_all).await;
        assert!(ended.exists() && orphan.exists(), "{call} {sweep_all}");
    }
    // The next pass that can removes them.
    maintenance.pass(now(), false).await;
    assert!(!ended.exists());
    maintenance.pass(now(), true).await;
    assert!(!orphan.exists());
}

#[tokio::test]
async fn an_upload_stored_while_a_sweep_runs_stays() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        for sweep_all in [false, true] {
            let store = scratch.store();
            let dir = tempfile::tempdir().unwrap();
            let (held_store, gate) = Stalled::new(Arc::clone(&store));
            let maintenance = maintenance(Arc::new(held_store), config(|_| {}), dir.path());
            // The sweep has its answer, and looks at the files only later.
            let last = if sweep_all {
                "unfinished_uploads"
            } else {
                "uploads_of"
            };
            gate.shut_after(last, true);
            let sweep = async {
                maintenance.pass(now(), sweep_all).await;
            };
            let arrives = async {
                assert!(until(async || gate.is_shut()).await, "{last} never came");
                let path = upload(dir.path(), "arrives", Duration::ZERO);
                let id = format!("arrives-{sweep_all}");
                create(store.as_ref(), &id, bytes(&path)).await;
                gate.open();
                path
            };
            let ((), path) = tokio::join!(sweep, arrives);
            assert!(path.exists(), "{} {sweep_all}", scratch.name());
        }
    })
    .await;
}

#[tokio::test]
async fn a_later_pass_forgets_the_uploads_it_removed_or_found_gone_and_keeps_the_young_ones() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let dir = tempfile::tempdir().unwrap();
    let removed = upload(dir.path(), "removed", OLD);
    let young = upload(dir.path(), "young", YOUNG);
    let vanished = upload(dir.path(), "vanished", OLD);
    let running = upload(dir.path(), "running", OLD);
    for (id, path) in [
        ("removed", &removed),
        ("young", &young),
        ("vanished", &vanished),
        ("running", &running),
    ] {
        create(store.as_ref(), id, bytes(path)).await;
    }
    let maintenance = maintenance(Arc::clone(&store), config(|_| {}), dir.path());
    maintenance.pass(now(), true).await;
    for id in ["removed", "young", "vanished"] {
        finish(store.as_ref(), id).await;
    }
    std::fs::remove_file(&vanished).unwrap();

    maintenance.pass(now(), false).await;
    assert!(!removed.exists());
    assert!(young.exists(), "too young to sweep");
    assert!(running.exists(), "an unfinished task reads it");

    // Files at the forgotten paths are another's now; the young one is
    // still this node's, and old by now.
    upload(dir.path(), "removed", OLD);
    upload(dir.path(), "vanished", OLD);
    upload(dir.path(), "young", OLD);
    maintenance.pass(now(), false).await;
    assert!(removed.exists(), "forgotten once removed");
    assert!(vanished.exists(), "forgotten once found gone");
    assert!(!young.exists(), "still known, and old now");
    assert!(running.exists());
}

#[tokio::test]
async fn an_upload_outside_the_folder_is_never_removed() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = upload(elsewhere.path(), "outside", OLD);
    create(store.as_ref(), "outside", bytes(&outside)).await;
    let maintenance = maintenance(Arc::clone(&store), config(|_| {}), dir.path());
    maintenance.pass(now(), true).await;
    finish(store.as_ref(), "outside").await;

    maintenance.pass(now(), false).await;
    assert!(outside.exists());
}

#[tokio::test]
async fn a_spawned_maintenance_runs_its_first_pass_at_once() {
    let scratch = Scratch::sqlite().await;
    let dir = tempfile::tempdir().unwrap();
    let orphan = upload(dir.path(), "orphan", OLD);
    let maintenance = maintenance(scratch.store(), config(|_| {}), dir.path());

    let running = maintenance.spawn(false);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while orphan.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the first pass never ran"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    running.abort();
}

#[tokio::test]
async fn a_spawned_maintenance_of_its_own_uploads_only_leaves_orphans_alone() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let dir = tempfile::tempdir().unwrap();
    let orphan = upload(dir.path(), "orphan", OLD);
    create(store.as_ref(), "running", bytes(&dir.path().join("read"))).await;
    let uploads = Uploads::new(dir.path().to_path_buf());
    let config = Arc::new(config(|_| {}));
    let maintenance = Maintenance::new(
        store,
        move || Arc::clone(&config),
        UploadSweep::new(uploads.clone(), NODE),
    );

    let running = maintenance.spawn(true);
    // The sweep notes the uploads tasks read just before it removes files.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while uploads.known().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the first pass never ran"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(orphan.exists(), "a task of another database may read it");
    running.abort();
}

#[test]
fn a_cutoff_lies_the_age_before_now() {
    assert_eq!(cutoff_before(1_000_000, 0), 1_000_000);
    assert_eq!(cutoff_before(1_000_000, 3_600), 996_400);
}

#[test]
fn an_age_of_u64_max_puts_the_cutoff_in_the_past_not_the_future() {
    let now = 1_800_000_000;
    assert_eq!(cutoff_before(now, u64::MAX), now - i64::MAX);
    assert!(cutoff_before(now, u64::MAX) < now);
}

#[test]
fn an_age_just_past_i64_max_is_clamped_like_i64_max() {
    let now = 1_800_000_000;
    let first_too_long = i64::MAX.unsigned_abs() + 1;
    assert_eq!(
        cutoff_before(now, first_too_long),
        cutoff_before(now, i64::MAX.unsigned_abs())
    );
}

#[test]
fn a_cutoff_before_a_negative_now_saturates_instead_of_overflowing() {
    assert_eq!(cutoff_before(-10, u64::MAX), i64::MIN);
}

#[tokio::test]
async fn a_pass_forgets_the_machines_not_seen_for_a_day() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for (name, hours) in [("gone", 25), ("away", 23)] {
            let node = Node {
                name: name.into(),
                kind: NodeKind::Main,
                process: "p1".into(),
                room: None,
                version: None,
                settings_hash: None,
                address: None,
                models_json: None,
            };
            store.put_node(&node).await.unwrap();
            let ago = Duration::from_secs(hours * 3600);
            scratch.set_last_seen(name, ago).await;
        }
        let uploads = tempfile::tempdir().unwrap();
        let keeping = maintenance(Arc::clone(&store), config(|_| {}), uploads.path());
        keeping.pass(now(), false).await;
        let left = store.nodes().await.unwrap();
        let left: Vec<_> = left.iter().map(|seen| seen.node.name.as_str()).collect();
        assert_eq!(left, ["away"], "{}", scratch.name());
    })
    .await;
}
