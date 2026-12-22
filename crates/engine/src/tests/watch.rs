//! Waiting for a task through the engine handle: [`Engine::wait_for`] ends at
//! the finish, the timeout or the stop.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{MediaKind, TaskState};

use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::HeldLoad;
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

/// The handle over [`CLASSIFY`] on `scratch`'s database, webhooks off, its
/// `vit` loads held by `held`; and its lifecycle, serving.
async fn held_engine(
    folders: &TinyFolders, scratch: &Scratch, held: &HeldLoad,
) -> (Engine, Lifecycle) {
    let mut config = config_in(folders.dir(), folders.models(), CLASSIFY);
    config.database = scratch.database();
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = engine_with_load_hook(
        Arc::new(config),
        store,
        None,
        uuid::Uuid::new_v4().to_string(),
        lifecycle.clone(),
        held.hook(),
    );
    (engine, lifecycle)
}

/// Classify of a tiny image; returns once its run waits for the held load.
async fn classify_held(engine: &Engine, held: &HeldLoad) -> String {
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
    let id = engine.classify(submission, None).await.unwrap().id;
    let reached = crate::testing::wait_within(WAIT, || held.held() > 0).await;
    assert!(reached, "the run never reached the load");
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_returns_the_task_as_it_is_at_the_timeout_and_the_finished_task_at_once() {
    let folders = TinyLive::new("").into_shared().1;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let held = HeldLoad::new("vit");
        let (engine, _) = held_engine(&folders, scratch, &held).await;
        let id = classify_held(&engine, &held).await;

        // Nothing moves while the load is held: the wait ends at its timeout
        // with the task as it is.
        let started = Instant::now();
        let now = engine
            .wait_for(&id, Duration::from_millis(200))
            .await
            .unwrap()
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(200), "{name}");
        assert!(!now.state.is_terminal(), "{name}: {now:?}");

        // Released, the task finishes well within the wait, which returns
        // as it does.
        let waiting = tokio::spawn({
            let engine = engine.clone();
            let id = id.clone();
            async move { engine.wait_for(&id, WAIT).await }
        });
        held.release();
        let started = Instant::now();
        let done = waiting.await.unwrap().unwrap().unwrap();
        assert_eq!(done.state, TaskState::Completed, "{name}");
        assert!(started.elapsed() < WAIT / 2, "{name}");

        assert!(
            engine
                .wait_for("missing", Duration::from_millis(10))
                .await
                .unwrap()
                .is_none(),
            "{name}"
        );
        engine.inspect().idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_ends_early_at_the_stop_but_not_at_the_drain() {
    let folders = TinyLive::new("").into_shared().1;
    let scratch = Scratch::sqlite().await;
    let held = HeldLoad::new("vit");
    let (engine, lifecycle) = held_engine(&folders, &scratch, &held).await;
    let id = classify_held(&engine, &held).await;
    let waiting = tokio::spawn({
        let engine = engine.clone();
        let id = id.clone();
        async move { engine.wait_for(&id, WAIT).await }
    });

    // A drain leaves waits waiting: one that starts now still runs to its
    // timeout.
    assert!(lifecycle.drain());
    let started = Instant::now();
    let now = engine
        .wait_for(&id, Duration::from_millis(200))
        .await
        .unwrap()
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(!now.state.is_terminal(), "{now:?}");
    assert!(!waiting.is_finished(), "the drain ended a wait");

    // The stop ends it, with the task as it is.
    lifecycle.stopping();
    let now = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the wait ends at the stop")
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!now.state.is_terminal(), "{now:?}");

    // One that starts while stopping returns at once.
    let started = Instant::now();
    let now = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert!(!now.state.is_terminal(), "{now:?}");
    assert!(started.elapsed() < Duration::from_secs(5));

    held.release();
    engine.inspect().idle().await;
}
