use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{ItemState, TaskState};

use crate::testing::{Fixture, NSFW, config_in, crashed_claim, pdq_config, ppm, task, wait_within};
use crate::{Engine, Submission};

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
    let (f, _gate) = Fixture::stalled(true).await;
    let (engine, sqlite) = (f.engine, f.storage);
    // A task nobody holds, which this instance could run.
    let mut queued = task("q", TaskState::Queued, ItemState::Queued, None);
    queued.items[0].models = vec!["nsfw".into()];
    queued.items[0].input = Submission::local_file().input;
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
        let (f, gate) = Fixture::stalled_with(true, 2).await;
        let engine = f.engine;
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
    let (f, _gate) = Fixture::stalled(true).await;
    let (engine, sqlite) = (f.engine, f.storage);
    // A task nobody holds, which this instance could run.
    let mut queued = task("q", TaskState::Queued, ItemState::Queued, None);
    queued.items[0].models = vec!["nsfw".into()];
    queued.items[0].input = Submission::local_file().input;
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
        let input = engine.upload(&ppm(64, 64, 7));
        assert_eq!(engine.classify_hash(&storage, input).await, ["known"]);
    }
}

#[tokio::test]
async fn a_drain_during_a_candidates_read_claims_nothing() {
    // A drain for a stop, then one by hand.
    for by_hand in [false, true] {
        let (f, gate) = Fixture::stalled(true).await;
        let (engine, sqlite) = (f.engine, f.storage);
        // A task nobody holds, which this instance could run.
        let mut queued = task("q", TaskState::Queued, ItemState::Queued, None);
        queued.items[0].models = vec!["nsfw".into()];
        queued.items[0].input = Submission::local_file().input;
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
    let (f, _gate) = Fixture::stalled(true).await;
    let (engine, sqlite) = (f.engine, f.storage);
    // Handed back after a database hiccup while drained: an upload of this
    // node's, which nobody else can run. And a task any instance may run.
    let upload = engine.staged_upload("mine.bin");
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
    open.items[0].input = Submission::local_file().input;
    sqlite.create_task(&open, None, None).await.unwrap();
    // Their items wait for the only slot.
    let _slot = engine.inner.gate.clone().acquire(0).await;

    assert!(engine.lifecycle().set_drained(true));
    engine.spawn_takeover();
    assert!(
        wait_within(Duration::from_secs(3), || engine.run_lost("mine")
            == Some(false))
        .await,
        "its own upload wasn't taken back"
    );
    // A few ticks on, the other is still nobody's.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(engine.run_lost("open"), None);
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
    let (f, _gate) = Fixture::stalled(true).await;
    let (engine, sqlite) = (f.engine, f.storage);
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
    let upload = engine.staged_upload("mine.bin");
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
        wait_within(Duration::from_secs(3), || engine.run_lost("mine")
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
    let (f, _gate) = Fixture::stalled(true).await;
    let engine = f.engine;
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
