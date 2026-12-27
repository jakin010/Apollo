//! The handle draining: a drain that comes while it starts, and its contact
//! with the database while it drains and stops.

use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::place::Place;
use apollo_domain::task::{RunProfile, Task, TaskKind};
use apollo_domain::{Input, MediaKind};
use apollo_storage::store::Storage;
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{FreeEnd, Freed};

use crate::Database;
use crate::lifecycle::{Engine, Lifecycle, Phase, Step};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

/// The pin's grace a claim in these tests is sent with: no pin lapses.
const GRACE: Duration = Duration::from_secs(600);

fn config(folders: &TinyFolders, scratch: &Scratch, lease_secs: u32) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), CLASSIFY);
    config.database = scratch.database();
    config.database.lease_secs = lease_secs;
    config
}

/// Stores the handle's plan `classify` as a revision, and the task `id`
/// running it over an image staged in the handle's upload folder, claimed
/// with `lease`.
async fn plant(engine: &Engine, store: &dyn Storage, id: &str, lease: &PlantedLease<'_>) {
    let plan = engine.live().catalog.plan("classify").unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    let input = Input::Bytes {
        path: engine.inspect().stage(&ppm(8, 8, 1)),
        kind: MediaKind::Image,
    };
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    store.create_plain(&task, input, Some(lease)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drain_during_startup_takes_nothing_over_and_never_serves() {
    let (_, folders) = TinyLive::new("").into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let lifecycle = Lifecycle::new();
        lifecycle.starting(Step::RecoveringTasks);
        let engine = Engine::with_lifecycle(
            Arc::new(config(&folders, scratch, 30)),
            Arc::clone(&store),
            None,
            "node-a".into(),
            lifecycle.clone(),
            None,
        )
        .unwrap();
        // A task a crash left, which a start takes over.
        let crashed = PlantedLease::new("crashed", "node-a", "process-0", GRACE);
        plant(&engine, store.as_ref(), "left", &crashed).await;
        assert!(!lifecycle.ready());

        // The stop comes while it recovers: it takes nothing, and the steps that
        // end afterwards don't make it ready. Alone on its database it frees
        // what the dead process held.
        assert!(lifecycle.drain());
        let freed = usize::from(!store.several_mains());
        assert_eq!(engine.recover().await.unwrap(), freed, "{name}");
        lifecycle.starting(Step::LoadingModels);
        engine.preloads_attempted().await;
        lifecycle.serving();
        assert_eq!(lifecycle.phase(), Phase::Draining, "{name}");
        assert!(!lifecycle.ready(), "{name}");
        let inspect = engine.inspect();
        assert_eq!(inspect.runs(), 0, "{name}");
        assert_eq!(inspect.in_flight(), 0, "{name}");

        // The crash counts once, here or with the next taker.
        let next = PlantedLease::new("next", "node-b", "process-1", GRACE);
        if store.several_mains() {
            let dropped = Freed::dropped(Place::Any);
            let end = store.free("left", crashed.token, &dropped).await;
            assert_eq!(end.unwrap(), FreeEnd::Freed, "{name}");
        }
        assert_eq!(
            store
                .take_plain("left", &next)
                .await
                .map(|claim| claim.attempts),
            Some(1),
            "{name}"
        );
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draining_handle_stays_in_touch_with_the_database_while_it_drains_and_stops() {
    let (_, folders) = TinyLive::new("").into_shared();
    let scratch = Scratch::sqlite().await;
    // A shared database, whose contact `/load` reports; a one-second lease.
    let (store, _gate) = Stalled::new_shared(scratch.store());
    let engine = Engine::new(
        Arc::new(config(&folders, &scratch, 1)),
        Arc::new(store),
        None,
    )
    .unwrap();
    // Recovery starts the clean-up.
    assert_eq!(engine.recover().await.unwrap(), 0);
    let lifecycle = engine.lifecycle();
    let in_touch = || matches!(lifecycle.load().database, Database::Ok { .. });

    // Idle, it has nothing else to ask the database, yet its contact stays
    // ok past two leases while it drains, and while it stops.
    assert!(lifecycle.drain());
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(in_touch(), "{:?}", lifecycle.load().database);
    lifecycle.stopping();
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(in_touch(), "{:?}", lifecycle.load().database);
    engine.shutdown().await;
}
