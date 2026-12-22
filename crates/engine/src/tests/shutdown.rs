//! The handle stopping: the claims its shutdown hands back, and a stop that
//! comes while recovery claims a task.

use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::task::{RunProfile, Task, TaskKind};
use apollo_domain::{Input, MediaKind};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{ClaimMode, Lease};

use crate::lifecycle::{Engine, Lifecycle, Phase, Step};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{ppm, wait_within};

const WAIT: Duration = Duration::from_secs(60);

/// The pin's grace a claim in these tests is sent with: no pin lapses.
const GRACE: Duration = Duration::from_secs(600);

const NODE: &str = "node-a";

/// The claim of this node's process that crashed while running the task.
fn crashed() -> Lease<'static> {
    Lease::new("crashed", NODE, "process-0", WAIT)
}

/// A claim another process takes after the stop.
fn later() -> Lease<'static> {
    Lease::new("later", "node-b", "process-1", WAIT)
}

fn config(folders: &TinyFolders, scratch: &Scratch) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), CLASSIFY);
    config.database = scratch.database();
    config
}

/// Stores the handle's plan `classify` as a revision, and the task `id`
/// running it over an image staged in the handle's upload folder, claimed
/// with `lease` (none: nobody holds it).
async fn plant(engine: &Engine, store: &dyn Storage, id: &str, lease: Option<&Lease<'_>>) {
    let plan = engine.live().catalog.plan("classify").unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    let input = Input::Bytes {
        path: engine.inspect().stage(&ppm(8, 8, 1)),
        kind: MediaKind::Image,
    };
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    store.create_plain(&task, input, lease).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_hands_back_only_its_own_claims() {
    let (_, folders) = TinyLive::new("").into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let inner = scratch.store();
        let (store, gate) = Stalled::new(Arc::clone(&inner));
        let config = Arc::new(config(&folders, scratch));
        let engine = Engine::with_node(config, Arc::new(store), None, NODE.into()).unwrap();
        // One task this handle runs, its run waiting at its first write.
        plant(&engine, inner.as_ref(), "mine", None).await;
        gate.hold_call("write_batch");
        assert_eq!(engine.recover().await.unwrap(), 1, "{name}");
        let inspect = engine.inspect();
        assert!(wait_within(WAIT, || inspect.run_lost("mine") == Some(false)).await);
        // And one a crash left, which it doesn't hold.
        plant(&engine, inner.as_ref(), "theirs", Some(&crashed())).await;

        engine.shutdown().await;

        // Its own was handed back: taking it counts no attempt.
        assert_eq!(
            inner
                .claim_task("mine", &later(), ClaimMode::Force, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(0),
            "{name}"
        );
        // Not its claim: still the crash's, so taking it over counts one.
        assert_eq!(
            inner
                .claim_task("theirs", &later(), ClaimMode::Force, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "{name}"
        );
        gate.release_call();
        inspect.idle().await;
        assert_eq!(inspect.in_flight(), 0, "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_recovery_hands_back_the_claim_it_was_making() {
    let (_, folders) = TinyLive::new("").into_shared();
    // The stop comes while the claim's answer is late (it landed), then
    // while the run's first read after the claim waits.
    for hold_answer in [true, false] {
        // One process's SQLite file, where a start takes the crash's claim.
        let scratch = Scratch::sqlite().await;
        let inner = scratch.store();
        let (store, gate) = Stalled::new(Arc::clone(&inner));
        let lifecycle = Lifecycle::new();
        lifecycle.starting(Step::RecoveringTasks);
        let engine = Engine::with_lifecycle(
            Arc::new(config(&folders, &scratch)),
            Arc::new(store),
            None,
            NODE.into(),
            lifecycle.clone(),
            None,
        )
        .unwrap();
        plant(&engine, inner.as_ref(), "t", Some(&crashed())).await;
        // Its run would wait at its first write, so the task is unfinished
        // at the hand-back.
        gate.hold_call("write_batch");

        // Recovery as the start runs it: dropped once a stop is asked for.
        gate.shut_after("claim_task", hold_answer);
        let start = tokio::spawn({
            let (engine, lifecycle) = (engine.clone(), lifecycle.clone());
            async move {
                tokio::select! {
                    biased;
                    () = lifecycle.reached(Phase::Draining) => None,
                    resumed = engine.recover() => Some(resumed),
                }
            }
        });
        assert!(
            wait_within(WAIT, || gate.is_shut()).await,
            "never claimed (answer held: {hold_answer})"
        );
        assert!(lifecycle.drain());
        let resumed = start.await.unwrap().map(Result::unwrap);
        if hold_answer {
            assert_eq!(resumed, None, "the stop ends the start");
        } else {
            // Nothing is read after the claim: recovery has ended, and the
            // claim is its run's, whose first read waits.
            assert_eq!(resumed, Some(1));
        }

        // The hand-back covers the claim recovery was making.
        lifecycle.stopping();
        gate.open();
        assert!(engine.hand_back().await, "answer held: {hold_answer}");
        let inspect = engine.inspect();
        assert_eq!(inspect.in_flight(), 0, "answer held: {hold_answer}");
        gate.release_call();
        inspect.idle().await;
        let next = Lease::new("next", "node-b", "process-1", WAIT);
        assert_eq!(
            inner
                .claim_task("t", &next, ClaimMode::Force, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "only the crash counts an attempt (answer held: {hold_answer})"
        );
    }
}
