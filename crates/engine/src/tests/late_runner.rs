//! A run that goes on after its task was taken over and finished elsewhere.

use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::slot::Unit;
use apollo_domain::task::{
    RunProfile, StepResult, StepState, Task, TaskKind, TaskState, WorkClass,
};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{Input, MediaKind};
use apollo_storage::dto::{FreeEnd, Freed, LineQuery, LineStart, QueriedLine, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished, Holder, TaskLease};

use crate::lifecycle::Engine;
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::live::TinyLive;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{ppm, wait_within};

const WAIT: Duration = Duration::from_secs(60);

/// Stores the handle's plan `classify` as a revision, and the task `id`
/// running it over an image staged in the handle's upload folder, held by
/// nobody.
async fn plant(engine: &Engine, store: &dyn Storage, id: &str) {
    let plan = engine.live().catalog.plan("classify").unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    let input = Input::Bytes {
        path: engine.inspect().stage(&ppm(8, 8, 1)),
        kind: MediaKind::Image,
    };
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    store.create_plain(&task, input, None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_run_leaves_its_task_and_results_as_the_node_that_took_it_over_finished_them() {
    let (_, folders) = TinyLive::new("").into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let inner = scratch.store();
        let (store, gate) = Stalled::new_shared(Arc::clone(&inner));
        let mut config = config_in(folders.dir(), folders.models(), CLASSIFY);
        config.database = scratch.database();
        // Renewals every third of a second.
        config.database.lease_secs = 1;
        let engine = Engine::new(Arc::new(config), Arc::new(store), None).unwrap();
        plant(&engine, inner.as_ref(), "late").await;
        // The run starts its task, then waits at its first write of results.
        gate.hold_call("write_batch");
        engine.recover().await.unwrap();
        let deadline = Instant::now() + WAIT;
        while inner.get_task("late").await.unwrap().unwrap().state != TaskState::Processing {
            assert!(Instant::now() < deadline, "{name}: the run never started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Meanwhile another node takes the task over, stores its step's
        // result and finishes it.
        scratch.expire_lease("late", Duration::from_secs(1)).await;
        let lapsed = inner.lapsed(None, 1).await.unwrap().tasks.remove(0).claim;
        let freed = Freed::lapsed(Place::Any);
        let end = inner.free("late", &lapsed.token, &freed).await.unwrap();
        assert_eq!(end, FreeEnd::Freed, "{name}");
        let line = QueriedLine {
            place: Place::Any,
            class: WorkClass::Interactive,
            open: true,
            start: LineStart::Start,
        };
        let look = LineQuery::first_page(vec![line], Vec::new(), Vec::new());
        let waiting = inner.waiting(&look).await.unwrap().tasks.remove(0);
        let holder = Holder::Main {
            name: "node-b".into(),
            process: "process-1".into(),
        };
        let other = TaskLease {
            token: "other",
            holder: &holder,
            ttl: WAIT,
        };
        let taken = inner.take(&waiting, &other, true).await.unwrap();
        assert!(taken.is_some(), "{name}");
        let plan = engine.live().catalog.plan("classify").unwrap().unwrap();
        let step = plan.steps().next().unwrap();
        let mut theirs = StepResult::queued(
            Unit::Part(0),
            step.name.clone(),
            step.model.clone(),
            step.from.clone(),
        );
        theirs.state = StepState::Done;
        theirs.value = Some(Value::Classification(Classification::new(vec![
            Prediction::new(0, "normal", 0.25),
            Prediction::new(1, "nsfw", 0.75),
        ])));
        let update = Update::new(&theirs, None);
        assert!(
            inner
                .write_batch("late", Fence::Claim("other"), &[(theirs.slot(), update)])
                .await
                .unwrap()
        );
        assert_eq!(
            inner
                .finish_plain(
                    "late",
                    TaskState::Completed,
                    None,
                    Fence::Claim("other"),
                    Delivery::Off
                )
                .await,
            Finished::Written
        );
        let finished = inner.get_task("late").await.unwrap().unwrap();

        // The late run finds its claim gone at its next renewal: it stops.
        let inspect = engine.inspect();
        assert!(
            wait_within(WAIT, || inspect.run_lost("late") != Some(false)).await,
            "{name}: the run never found its claim gone"
        );

        // Its write goes through, and lands nowhere; nor does a finish.
        gate.release_call();
        inspect.in_flight_drops_to_zero().await;
        inspect.idle().await;
        let task = inspect.task("late").await.unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        assert_eq!(task.error, None, "{name}");
        assert_eq!(task.finished_at, finished.finished_at, "{name}");
        let results = inspect.results("late").await;
        assert_eq!(results.len(), 1, "{name}: {results:?}");
        assert_eq!(results[0].1.value, theirs.value, "{name}");
        engine.shutdown().await;
    })
    .await;
}
