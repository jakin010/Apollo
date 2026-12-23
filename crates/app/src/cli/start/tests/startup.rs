use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::TaskState;
use apollo_domain::task::{Input, RunProfile, Task, TaskKind};
use apollo_engine::{Lifecycle, Step};
use apollo_storage::store::{BlocklistStore, TaskStore};
use apollo_storage::testing::{SqliteScratch, StorageTestExt};
use tokio::sync::mpsc;

use super::setup::{JUDGE, config_in, judging, model_in, run_in, until};
use crate::Failure;
use crate::daemon::PidFile;
use crate::ext::{EngineExt, LifecycleExt};
#[cfg(unix)]
use crate::status::Client;
use crate::testing::{PROMPT, assert_in, get, start_health};

#[tokio::test]
async fn a_start_that_cannot_bind_its_port_leaves_the_pid_file_alone() {
    let dir = tempfile::tempdir().unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let pid_file = dir.path().join("apollo.pid");
    std::fs::write(&pid_file, "1").unwrap();
    let app = format!("endpoint = \"127.0.0.1\"\nport = {port}\n");
    let config = config_in(&dir, &app, "").parse::<Config>().unwrap();
    let err = run_in(&dir, None)
        .serve(config, Lifecycle::new())
        .await
        .unwrap_err();
    assert_eq!(format!("{err}"), format!("binding 127.0.0.1:{port}"));
    assert_eq!(std::fs::read_to_string(&pid_file).unwrap(), "1");
}

#[cfg(unix)]
#[tokio::test]
async fn a_second_start_while_one_runs_is_refused_and_the_first_stays_reachable() {
    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    let app = "endpoint = \"127.0.0.1\"\nport = 0\n";
    let config = config_in(&dir, app, "").parse::<Config>().unwrap();
    let served = tokio::spawn(run_in(&dir, None).serve(config, lc.clone()));
    until("never ready", Duration::from_secs(5), || lc.ready()).await;

    let pid_file = dir.path().join("apollo.pid");
    let socket = dir.path().join("s.sock");
    let config = config_in(&dir, app, "").parse::<Config>().unwrap();
    let err = run_in(&dir, None)
        .serve(config, Lifecycle::new())
        .await
        .unwrap_err();
    assert_eq!(
        format!("{err:#}"),
        format!(
            "apollo is already running (pid {}); it answers on the status socket {}",
            std::process::id(),
            socket.display()
        )
    );
    assert_eq!(
        std::fs::read_to_string(&pid_file).unwrap(),
        std::process::id().to_string()
    );
    let path = socket.clone();
    let status = tokio::task::spawn_blocking(move || Client::new(vec![path.into()]).status())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.phase.as_deref(), Some("serving"));

    signal.send(()).unwrap();
    signal.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .expect("stopped")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert!(!pid_file.exists(), "the PID file stayed");
    assert!(!socket.exists(), "the status socket stayed");
}

#[cfg(unix)]
#[tokio::test]
async fn a_start_beside_a_server_that_holds_no_pid_lock_is_refused_and_leaves_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    let app = "endpoint = \"127.0.0.1\"\nport = 0\n";
    // A server from an earlier build: its PID file is unlocked, so here
    // the running one locks another path.
    let mut first = run_in(&dir, None);
    first.pid_file = Some(dir.path().join("elsewhere.pid"));
    let config = config_in(&dir, app, "").parse::<Config>().unwrap();
    let served = tokio::spawn(first.serve(config, lc.clone()));
    until("never ready", Duration::from_secs(5), || lc.ready()).await;
    let pid_file = dir.path().join("apollo.pid");
    std::fs::write(&pid_file, "1").unwrap();

    let socket = dir.path().join("s.sock");
    let config = config_in(&dir, app, "").parse::<Config>().unwrap();
    let err = run_in(&dir, None)
        .serve(config, Lifecycle::new())
        .await
        .unwrap_err();
    assert_eq!(
        format!("{err:#}"),
        format!(
            "apollo is already running (pid {}); it answers on the status socket {}",
            std::process::id(),
            socket.display()
        )
    );
    assert_eq!(std::fs::read_to_string(&pid_file).unwrap(), "1");
    assert!(socket.exists(), "the status socket was removed");

    signal.send(()).unwrap();
    signal.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .expect("stopped")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
}

#[tokio::test]
async fn a_first_start_before_its_blocklist_is_created_still_starts() {
    let dir = tempfile::tempdir().unwrap();
    // The list is created through the running server (CreateList), so
    // its absence can't fail the start.
    let app = "endpoint = \"127.0.0.1\"\nport = 0\n";
    let model = "[models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
                 list = \"known\"\ncategories = { 1 = \"known\" }\n";
    let config = config_in(&dir, app, model).parse::<Config>().unwrap();
    let lc = Lifecycle::new();
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    let served = tokio::spawn(run_in(&dir, None).serve(config, lc.clone()));
    until("never ready", Duration::from_secs(5), || {
        lc.ready() || served.is_finished()
    })
    .await;
    assert!(!served.is_finished(), "{:?}", served.await);

    signal.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), served)
        .await
        .expect("never stopped")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
}

#[tokio::test]
async fn the_listener_answers_while_storage_opens() {
    let dir = tempfile::tempdir().unwrap();
    // A database host that takes connections and never answers.
    let db = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let db_addr = db.local_addr().unwrap();
    let (reached, reached_db) = tokio::sync::oneshot::channel();
    let held = tokio::spawn(async move {
        let mut reached = Some(reached);
        let mut held = Vec::new();
        while let Ok((stream, _)) = db.accept().await {
            held.push(stream);
            if let Some(reached) = reached.take() {
                let _ = reached.send(());
            }
        }
    });
    let lc = Lifecycle::new();
    // First, as `Run::foreground` starts it.
    let addr = start_health("", &lc).await;
    let toml = format!(
        "[app]\nnode_id = \"n\"\ncache_dir = \"{}\"\n[auth]\nenabled = false\n\
         [database]\nbackend = \"surrealdb\"\n\
         [database.surrealdb]\nurl = \"ws://{db_addr}\"\nnamespace = \"n\"\ndatabase = \"d\"\n",
        dir.path().display()
    );
    let config = toml.parse::<Config>().unwrap();
    let started = tokio::spawn(run_in(&dir, None).serve(config, lc.clone()));

    tokio::time::timeout(Duration::from_secs(5), reached_db)
        .await
        .expect("storage never connected")
        .unwrap();
    let at = std::time::Instant::now();
    assert_eq!(get(addr, "/livez").await, (200, "ok\n".into()));
    let (status, body) = get(addr, "/readyz").await;
    assert!(at.elapsed() < PROMPT, "{:?}", at.elapsed());
    assert_eq!(status, 503);
    assert!(
        body.starts_with("not ready: starting (opening database, "),
        "{body}"
    );
    assert!(!started.is_finished(), "storage opened");

    // A stop while it opens ends the start at once, cleanly; the probes
    // still answer.
    assert!(lc.drain());
    let ended = tokio::time::timeout(Duration::from_secs(1), started)
        .await
        .expect("the start ended")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(
        get(addr, "/readyz").await,
        (503, "not ready: stopping\n".into())
    );
    held.abort();
}

#[tokio::test]
async fn readiness_waits_for_a_pinned_model_to_load() {
    use apollo_engine::testing::HeldLoad;
    use apollo_engine::testing::held_load::engine_with_load_hook;

    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let addr = start_health("", &lc).await;

    // A server as `Run::serve` starts it, with a model kept in memory
    // whose weights take as long as the test says.
    let list = dir.path().join("known.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let toml = format!(
        "[app]\ncache_dir = \"{}\"\n[database.sqlite]\npath = \"{}\"\n\
         [models.known]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\" }}\nkeep_in_memory = true\n",
        dir.path().display(),
        dir.path().join("apollo.db").display(),
        list.display()
    );
    let config = toml.parse::<Config>().unwrap();
    config.validate().unwrap();
    let storage = apollo_storage::store::open(&config.database).await.unwrap();
    let held = HeldLoad::new("known");
    let engine = engine_with_load_hook(
        Arc::new(config),
        storage,
        None,
        "n".into(),
        lc.clone(),
        held.hook(),
    );
    assert_in(&engine, &dir);
    lc.starting(Step::LoadingModels);
    engine.ready_after_preloads();

    // Not ready while it loads...
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while held.held() == 0 {
        assert!(std::time::Instant::now() < deadline, "never loaded");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!lc.ready());
    let (status, body) = get(addr, "/readyz").await;
    assert_eq!(status, 503);
    assert!(
        body.starts_with("not ready: starting (loading models, "),
        "{body}"
    );

    // ...and ready once it has.
    held.release();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !lc.ready() {
        assert!(std::time::Instant::now() < deadline, "never ready");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(get(addr, "/readyz").await, (200, "ok\n".into()));
    lc.stopping();
}

#[tokio::test]
async fn a_start_without_a_usable_subject_secret_fails_before_it_opens_anything() {
    const MARKER: &str = "marker-of-the-secret";
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("short"), MARKER).unwrap();
    let model = model_in(&dir);
    // Taken, so a start that gets as far as its port fails on that.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let names = |file: &str| {
        let path = dir.path().join(file);
        format!("privacy.subject_key_secret_file `{}`: ", path.display())
    };
    let unset = "judge `profiles` needs a subject secret: set `[privacy].subject_key_secret_file`";
    for (rest, file, message) in [
        (JUDGE, None, unset.to_string()),
        (JUDGE, Some("gone"), names("gone")),
        (JUDGE, Some("short"), names("short")),
        (model.as_str(), Some("gone"), names("gone")),
    ] {
        let config = judging(&dir, port, rest, file);
        let started = run_in(&dir, None).serve(config, Lifecycle::new());
        let error = started.await.unwrap_err();
        assert!(format!("{error:#}").starts_with(&message), "{error:#}");
        assert!(
            !format!("{error:#} {error:?}").contains(MARKER),
            "{error:?}"
        );
        assert_eq!(Failure::from(&error).code(), 78);
        assert!(!dir.path().join("apollo.db").exists(), "{file:?}");
    }
}

#[tokio::test]
async fn a_start_without_a_judge_takes_its_steps_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = SqliteScratch::create().await;
    let store = scratch.store();
    store.blocklist_create("known").await.unwrap();
    // A version no list has: the header can't be read.
    scratch.set_blocklist_header("known", u64::MAX, "e").await;
    let task = Task::new("t", TaskKind::Classify, "rev", RunProfile::Normal, None);
    store
        .create_plain(&task, Input::Text("a".into()), None)
        .await;

    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let pid_file = dir.path().join("apollo.pid");
    let held = PidFile::create_at(pid_file).unwrap();
    // A start with the last `faults` steps of the order at fault.
    let start = |faults: usize, lc: &Lifecycle| {
        let database = if faults > 4 {
            dir.path()
        } else {
            scratch.path()
        };
        let auth = if faults > 3 {
            "public_key = \"no key\""
        } else {
            "enabled = false"
        };
        let port = if faults > 2 { port } else { 0 };
        let toml = format!(
            "[app]\nnode_id = \"n\"\ndevice = \"cpu\"\ncache_dir = \"{}\"\n\
             endpoint = \"127.0.0.1\"\nport = {port}\n[auth]\n{auth}\n\
             [database.sqlite]\npath = \"{}\"\n\
             [models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
             list = \"known\"\ncategories = {{ 1 = \"known\" }}\n",
            dir.path().display(),
            database.display()
        );
        run_in(&dir, None).serve(toml.parse().unwrap(), lc.clone())
    };
    // Each fails on its first fault, so that step comes before the others.
    let refused = async |faults: usize, message: &str| {
        let error = start(faults, &Lifecycle::new()).await.unwrap_err();
        let error = format!("{error:#}");
        assert!(error.starts_with(message), "{message}: {error}");
        let (claim, _) = scratch.lease("t").await;
        assert_eq!(claim, None, "{message}: the task was taken");
    };
    refused(5, "opening storage").await;
    refused(4, "configuring authentication").await;
    refused(3, &format!("binding 127.0.0.1:{port}")).await;
    refused(2, "apollo is already running").await;
    drop(held);
    refused(1, "loading the blocklists from the database").await;

    scratch.set_blocklist_header("known", 0, "e").await;
    let lc = Lifecycle::new();
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    let served = start(0, &lc);
    let stopped = async {
        until("never ready", Duration::from_secs(5), || lc.ready()).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while store.get_task("t").await.unwrap().unwrap().state == TaskState::Queued {
            assert!(std::time::Instant::now() < deadline, "never recovered");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        signal.send(()).unwrap();
    };
    let (ended, ()) = tokio::join!(served, stopped);
    assert!(ended.is_ok(), "{ended:?}");
}

#[tokio::test]
async fn a_start_with_a_judge_and_its_secret_serves_and_so_does_one_without_either() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("secret"), "1".repeat(32)).unwrap();
    let model = model_in(&dir);
    for (rest, file) in [(model.as_str(), None), (JUDGE, Some("secret"))] {
        let config = judging(&dir, 0, rest, file);
        let database = config.database.clone();
        let lc = Lifecycle::new();
        let (signal, signals) = mpsc::unbounded_channel();
        lc.stop_on(signals);
        let served = tokio::spawn(run_in(&dir, None).serve(config, lc.clone()));
        until("never ready", Duration::from_secs(5), || {
            lc.ready() || served.is_finished()
        })
        .await;
        assert!(!served.is_finished(), "{:?}", served.await);
        let db = apollo_storage::store::open(&database).await.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while db.secret_id().await.unwrap().is_some() != file.is_some() {
            assert!(std::time::Instant::now() < deadline, "{file:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        signal.send(()).unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(10), served)
            .await
            .expect("never stopped")
            .unwrap();
        assert!(ended.is_ok(), "{ended:?}");
    }
}
