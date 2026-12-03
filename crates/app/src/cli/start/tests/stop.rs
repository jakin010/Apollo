use std::time::Duration;

use apollo_config::Config;
use apollo_engine::{Lifecycle, Phase, Step};
use tokio::sync::mpsc;

use super::setup::{config_in, model_in, run_in, until};
use crate::ext::LifecycleExt;
#[cfg(unix)]
use crate::status::Client;
use crate::testing::{engine_in, get};

#[cfg(unix)]
#[tokio::test]
async fn a_server_drained_by_hand_then_signalled_drains_and_stops() {
    use crate::status::DrainOutcome;
    use crate::testing::start_with_agent;
    use tokio::io::AsyncReadExt;

    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    let (health, agent) = start_with_agent("", &lc).await;
    let agent_line = || async move {
        let mut stream = tokio::net::TcpStream::connect(agent).await.unwrap();
        let mut line = String::new();
        stream.read_to_string(&mut line).await.unwrap();
        line
    };

    // The real start, with a drain delay of 2 s.
    let app = "endpoint = \"127.0.0.1\"\nport = 0\ndrain_delay_secs = 2\n";
    let config = config_in(&dir, app, "").parse::<Config>().unwrap();
    let served = tokio::spawn(run_in(&dir, None).serve(config, lc.clone()));
    until("never ready", Duration::from_secs(5), || lc.ready()).await;

    // Found where the other commands look: the PID file and the socket.
    let pid_file = dir.path().join("apollo.pid");
    let socket = dir.path().join("s.sock");
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert_eq!(pid, std::process::id().to_string());
    let ask = |on: bool| {
        let path = socket.clone();
        tokio::task::spawn_blocking(move || Client::new(vec![path.into()]).drain(on))
    };
    let report = || {
        let path = socket.clone();
        tokio::task::spawn_blocking(move || Client::new(vec![path.into()]).status())
    };
    let outcome = |drained, changed, ready| DrainOutcome {
        drained,
        changed,
        phase: "serving".into(),
        ready,
    };
    let status = report().await.unwrap().unwrap();
    assert_eq!(
        (status.phase.as_deref(), status.step, status.drained),
        (Some("serving"), None, Some(false))
    );

    // Drained: unready everywhere, weight 0, still serving.
    assert_eq!(
        ask(true).await.unwrap().unwrap(),
        outcome(true, true, false)
    );
    for path in ["/readyz", "/", "/readyz/strict"] {
        assert_eq!(
            get(health, path).await,
            (503, "not ready: drained\n".into()),
            "{path}"
        );
    }
    assert_eq!(get(health, "/livez").await, (200, "ok\n".into()));
    assert_eq!(agent_line().await, "drain\n");
    assert_eq!(lc.weight(), 0);
    assert!(!lc.taking_work());
    let status = report().await.unwrap().unwrap();
    assert_eq!(
        (status.phase.as_deref(), status.drained),
        (Some("serving"), Some(true))
    );
    assert_eq!(status.load.unwrap().weight, 0);
    assert_eq!(
        ask(true).await.unwrap().unwrap(),
        outcome(true, false, false)
    );

    // Undone: ready again.
    assert_eq!(
        ask(false).await.unwrap().unwrap(),
        outcome(false, true, true)
    );
    assert_eq!(get(health, "/readyz").await, (200, "ok\n".into()));
    assert!(agent_line().await.starts_with("up ready "));
    assert!(lc.weight() > 0 && lc.taking_work());
    assert_eq!(report().await.unwrap().unwrap().drained, Some(false));

    // A signal after the undrain drains, then stops, as usual.
    signal.send(()).unwrap();
    until("no drain", Duration::from_secs(1), || {
        lc.phase() != Phase::Serving
    })
    .await;
    assert_eq!(
        get(health, "/readyz").await,
        (503, "not ready: draining\n".into())
    );
    assert_eq!(agent_line().await, "drain\n");
    // The start ends by itself once the delay has passed, and cleans up.
    let ended = tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .expect("stopped after the drain delay")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(lc.phase(), Phase::Stopping);
    assert_eq!(
        get(health, "/readyz").await,
        (503, "not ready: stopping\n".into())
    );
    assert!(!lc.forced(), "one signal is no forced stop");
    assert!(!pid_file.exists(), "the PID file stayed");
    assert!(!socket.exists(), "the status socket stayed");
}

#[tokio::test]
async fn a_second_signal_stops_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    // A drain delay the test never waits out.
    let app = "endpoint = \"127.0.0.1\"\nport = 0\ndrain_delay_secs = 600\n";
    let config = config_in(&dir, app, "").parse::<Config>().unwrap();
    let served = tokio::spawn(run_in(&dir, None).serve(config, lc.clone()));
    until("never ready", Duration::from_secs(5), || lc.ready()).await;

    signal.send(()).unwrap();
    until("no drain", Duration::from_secs(1), || {
        lc.phase() == Phase::Draining
    })
    .await;
    assert!(!lc.forced());
    signal.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(2), served)
        .await
        .expect("stopped at once")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert!(lc.forced());
    assert_eq!(lc.phase(), Phase::Stopping);
}

#[tokio::test]
async fn a_stop_hands_back_the_tasks_still_running() {
    use apollo_domain::{Input, Item, ItemState, Task, TaskState, Url};

    let dir = tempfile::tempdir().unwrap();
    // An input whose download never gets an answer, so its run is still
    // going when the server stops.
    let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/a.png", source.local_addr().unwrap());
    let app = "endpoint = \"127.0.0.1\"\nport = 0\n";
    let rest = format!("{}[limits]\nblock_private_ips = false\n", model_in(&dir));
    let config = config_in(&dir, app, &rest).parse::<Config>().unwrap();
    // Left in flight by an earlier run, so the start takes it over.
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let input = Input::Image(Url {
        main: url,
        fallback: None,
    });
    let mut item = Item::new(input, vec!["known".into()], None);
    item.state = ItemState::Processing;
    let mut task = Task::new("t", vec![item], None);
    task.state = TaskState::Processing;
    storage.create_task(&task, None, None).await.unwrap();

    let lc = Lifecycle::new();
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    let served = tokio::spawn(run_in(&dir, None).serve(config, lc.clone()));
    let _download = tokio::time::timeout(Duration::from_secs(5), source.accept())
        .await
        .expect("the task never ran")
        .unwrap();

    signal.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), served)
        .await
        .expect("never stopped")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert!(!lc.forced());
    // Handed back: the next claim counts no resume attempt.
    let next = apollo_storage::Lease {
        token: "next",
        node: "other",
        process: "p",
        ttl: Duration::from_secs(30),
    };
    assert_eq!(
        storage
            .claim_task("t", &next, apollo_storage::ClaimMode::Force, Duration::ZERO)
            .await
            .unwrap(),
        Some(0),
        "the stop left its claim to lapse"
    );
}

#[tokio::test]
async fn a_second_signal_while_starting_skips_the_hand_back() {
    let dir = tempfile::tempdir().unwrap();
    let lc = Lifecycle::new();
    let (engine, gate) = engine_in(&dir, &lc, false).await;
    let (signal, signals) = mpsc::unbounded_channel();
    lc.stop_on(signals);
    lc.starting(Step::RecoveringTasks);

    // The first signal ends the start, which hands the tasks back to a
    // store that doesn't answer...
    gate.shut();
    signal.send(()).unwrap();
    until("no drain", Duration::from_secs(1), || {
        lc.phase() == Phase::Draining
    })
    .await;
    let ended = tokio::spawn({
        let lc = lc.clone();
        async move { lc.stopped_starting(Some(&engine)).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!ended.is_finished(), "the store answered");

    // ...and a second one ends it at once, well within the hand-back
    // limit.
    signal.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(1), ended)
        .await
        .expect("ended at once")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert!(lc.forced());
}
