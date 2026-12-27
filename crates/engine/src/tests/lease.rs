//! The handle's claims: renewals that keep a run going past its lease, and a
//! task whose lease lapsed, rerun with the steps it had finished.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind, TaskState};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{Input, MediaKind};
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Fence, Lease};

use crate::lifecycle::Engine;
use crate::testing::config::{CLASSIFY, GATED, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

/// The claim of an instance that crashed while running the task.
const CRASHED: &str = "crashed";

/// The handle over `toml` on `store`, `scratch`'s database, with a
/// one-second lease: renewals every third of a second, and a takeover pass
/// as often once recovery starts it.
fn engine(folders: &TinyFolders, scratch: &Scratch, toml: &str, store: Arc<dyn Storage>) -> Engine {
    let mut config: Config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config.database.lease_secs = 1;
    Engine::new(Arc::new(config), store, None).unwrap()
}

/// Stores the handle's plan `plan` as a revision, and the task `id` running
/// it over an image staged in the handle's upload folder, claimed with
/// `lease` (none: nobody holds it).
async fn plant(
    engine: &Engine, store: &dyn Storage, id: &str, plan: &str, lease: Option<&Lease<'_>>,
) -> Task {
    let plan = engine.live().catalog.plan(plan).unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    let input = Input::Bytes {
        path: engine.inspect().stage(&ppm(8, 8, 1)),
        kind: MediaKind::Image,
    };
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    store.create_plain(&task, input, lease).await;
    task
}

#[tokio::test(flavor = "multi_thread")]
async fn renewals_that_answer_keep_a_run_going_past_its_lease() {
    let (_, folders) = TinyLive::new("").into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (store, gate) = Stalled::new_shared(scratch.store());
        let store: Arc<dyn Storage> = Arc::new(store);
        let engine = engine(&folders, scratch, CLASSIFY, Arc::clone(&store));
        plant(&engine, store.as_ref(), "kept", "classify", None).await;
        // Its run waits at its first write of results.
        gate.hold_call("write_batch");
        assert_eq!(engine.recover().await.unwrap(), 0, "{name}");
        let inspect = engine.inspect();

        // Three leases on, its renewals still hold the claim.
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(inspect.run_lost("kept"), Some(false), "{name}");
        let (holder, ahead) = scratch.lease("kept").await;
        assert!(
            holder.is_some_and(|holder| holder.starts_with(&format!("main:{}", engine.node()))),
            "{name}"
        );
        assert!(ahead, "{name}: the lease ran out");

        // Let through, it runs to its end, as without leases.
        gate.release_call();
        let task = inspect.finished("kept").await;
        assert_eq!(task.state, TaskState::Completed, "{name}");
        inspect.idle().await;
        assert_eq!(inspect.in_flight(), 0, "{name}");
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_whose_lease_lapsed_is_rerun_keeping_the_steps_it_had_finished() {
    let (_, folders) = TinyLive::new("").into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        // A shared database, where only a takeover takes a lapsed lease.
        let (store, _gate) = Stalled::new_shared(scratch.store());
        let store: Arc<dyn Storage> = Arc::new(store);
        let engine = engine(&folders, scratch, GATED, Arc::clone(&store));
        let crashed = Lease::new(CRASHED, "node-gone", "process-0", WAIT);
        let task = plant(&engine, store.as_ref(), "rerun", "gated", Some(&crashed)).await;
        // The crashed run finished `first`, with a score under its gate.
        let plan = engine.live().catalog.plan("gated").unwrap().unwrap();
        let first = plan.steps().next().unwrap();
        let mut earlier = StepResult::queued(
            Unit::Part(0),
            first.name.clone(),
            first.model.clone(),
            first.from.clone(),
        );
        earlier.state = StepState::Done;
        earlier.value = Some(Value::Classification(Classification::new(vec![
            Prediction::new(0, "normal", 0.999),
            Prediction::new(1, "nsfw", 0.001),
        ])));
        let update = Update::new(&earlier, None);
        assert!(
            store
                .write_batch(&task.id, Fence::Claim(CRASHED), &[(earlier.slot(), update)])
                .await
                .unwrap()
        );
        scratch.expire_lease("rerun", Duration::from_secs(1)).await;

        // Recovery starts the takeover loop, which takes the lapsed lease
        // over once the handle has been in touch with the database for a
        // lease.
        engine.recover().await.unwrap();
        let task = engine.wait_for("rerun", WAIT).await.unwrap().unwrap();
        // Run again, the tiny vit's own `first` would have gated `second`.
        assert_eq!(task.state, TaskState::Completed, "{name}");
        let inspect = engine.inspect();
        let results: BTreeMap<String, Update> = inspect
            .results("rerun")
            .await
            .into_iter()
            .map(|(Slot::Unit { step, .. }, update)| (step.to_string(), update))
            .collect();
        assert_eq!(
            results["first"].value, earlier.value,
            "{name}: `first` ran again"
        );
        assert_eq!(results["second"].state, StepState::Done, "{name}");
        assert_eq!(
            scratch.attempts("rerun").await,
            0,
            "{name}: a crash after progress doesn't count"
        );
        inspect.idle().await;
        assert_eq!(inspect.in_flight(), 0, "{name}");
        engine.shutdown().await;
    })
    .await;
}
