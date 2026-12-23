//! What the tests of reads, cancels and deletes share: a node's scheduler
//! and tasks on a scratch database, and planted tasks.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::judgement::{
    Coverage, JudgedLabel, JudgedSet, Judgement, ReviewEntry, ReviewLabel, SetAbout, SetKind,
    UnitRef,
};
use apollo_domain::plan::ValueRef;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{
    RunProfile, SkipReason, StepResult, StepState, Task, TaskKind, TaskState,
};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{Input, MediaKind};
use apollo_policy::testing::full_policy;
use apollo_storage::dto::{Finish, Finished, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Lease};

use crate::admission::Admission;
use crate::live::Live;
use crate::scheduler::Scheduler;
use crate::tasks::Tasks;
use crate::testing;
use crate::testing::config::CLASSIFY;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::stalled::{StallGate, Stalled};
use crate::uploads::Uploads;

pub(super) const NODE: &str = "node-a";
pub(super) const OTHER_NODE: &str = "node-b";
pub(super) const PROCESS: &str = "process-1";
pub(super) const LONG: Duration = Duration::from_secs(60);

/// The tiny vit's snapshot with the plan `classify` (and `extra` config),
/// shared, and its folders.
pub(super) fn tiny(extra: &str) -> (Arc<Live>, TinyFolders) {
    TinyLive::new(&format!("{extra}\n{CLASSIFY}")).into_shared()
}

pub(super) fn uploads(folders: &TinyFolders) -> Uploads {
    let dir = folders.dir().join("uploads");
    std::fs::create_dir_all(&dir).unwrap();
    Uploads::new(dir)
}

/// A node on `store`: its scheduler, and its tasks acting on `tasks_store`
/// (the same database).
pub(super) fn node(
    store: Arc<dyn Storage>, tasks_store: Arc<dyn Storage>, live: &Arc<Live>,
    folders: &TinyFolders, node: &str,
) -> (Scheduler, Tasks) {
    let uploads = uploads(folders);
    let scheduler = Scheduler::new(
        store,
        Arc::clone(live),
        Admission::default(),
        uploads.dir().to_path_buf(),
        node,
        PROCESS,
        LONG,
    );
    let tasks = Tasks::new(tasks_store, scheduler.clone(), uploads);
    (scheduler, tasks)
}

/// A binary PPM image the tiny vit classifies.
pub(super) fn ppm(seed: u32) -> Vec<u8> {
    let mut bytes = b"P6\n8 8\n255\n".to_vec();
    bytes.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + seed * 101) as u8));
    bytes
}

/// Stores the plan `classify` of `live` as a revision, and the task `id`
/// running it over an upload staged in the folders' upload folder, claimed
/// with `lease` (none: nobody holds it). Returns the upload's path.
pub(super) async fn plant(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, lease: Option<&Lease<'_>>,
) -> PathBuf {
    let task = Task::new(id, TaskKind::Classify, "", RunProfile::Normal, None);
    let image = ppm(id.len() as u32);
    plant_task(
        store,
        live,
        folders,
        task,
        "classify",
        lease,
        (MediaKind::Image, &image),
    )
    .await
}

/// [`plant`] of `task` (its revision set here) running the plan `plan` over
/// an upload of `kind` holding `bytes`.
pub(super) async fn plant_task(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, mut task: Task, plan: &str,
    lease: Option<&Lease<'_>>, (kind, bytes): (MediaKind, &[u8]),
) -> PathBuf {
    let id = task.id.clone();
    let plan = live.catalog.plan(plan).unwrap().unwrap();
    let compiled = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&compiled).to_hex().to_string();
    store.put_revision(&revision, &compiled).await.unwrap();
    let path = uploads(folders).dir().join(format!("{id}.upload"));
    std::fs::write(&path, bytes).unwrap();
    let input = Input::Bytes {
        path: path.clone(),
        kind,
    };
    task.revision = revision;
    store.create_plain(&task, input, lease).await;
    path
}

/// Stores the policy that uses every key and returns its revision. Its text
/// screens are `injection` and `toxicity`, then `spam`.
pub(super) async fn plant_policy(store: &dyn Storage) -> String {
    let policy = full_policy();
    let revision = policy.revision();
    store
        .put_revision(&revision, policy.to_json().as_bytes())
        .await
        .unwrap();
    revision
}

/// Stores the judge task `id` of `revision`, which nobody holds, with
/// `results`. The revision isn't stored here.
pub(super) async fn plant_judge(
    store: &dyn Storage, id: &str, revision: &str, results: &[(Slot, Update)],
) {
    testing::plant_judge(store, id, Some("spam"), revision, None).await;
    if !results.is_empty() {
        let wrote = store.write_batch(id, Fence::Unchecked, results).await;
        assert!(wrote.unwrap(), "the results of `{id}` were not written");
    }
}

/// [`plant_judge`], completed with [`judgement`].
pub(super) async fn plant_judged(
    store: &dyn Storage, id: &str, revision: &str, results: &[(Slot, Update)],
) {
    plant_judge(store, id, revision, results).await;
    let finish = Finish {
        judgement: Some(judgement(id)),
        ..Finish::new(TaskState::Completed)
    };
    finish_judge(store, id, &finish).await;
}

/// Ends the task `id`, which nobody holds, with `finish`.
pub(super) async fn finish_judge(store: &dyn Storage, id: &str, finish: &Finish) {
    let finished = store
        .finish_task(id, Fence::Unchecked, Delivery::Off, finish)
        .await
        .unwrap();
    assert_eq!(finished, Finished::Written, "{id}");
}

/// A judgement that reached `tier`, with one label and one unit to review.
pub(super) fn judgement(tier: &str) -> Judgement {
    let bio = UnitRef::Field("bio".parse().unwrap());
    Judgement {
        sets: vec![JudgedSet {
            id: "harm".into(),
            kind: SetKind::Multi,
            about: SetAbout::Content,
            labels: vec![JudgedLabel {
                id: "spam".into(),
                score: Some(0.75),
                triggered: true,
                provisional: false,
                abstained: None,
                floor_hit: false,
                partial: false,
                evidence: None,
                audited: false,
                margin: None,
                audit_probability: None,
            }],
            abstained: None,
        }],
        review: vec![ReviewEntry {
            unit: bio,
            ranked: true,
            blocklist_hit: false,
            floor_hit: false,
            labels: vec![ReviewLabel {
                set: Some("harm".into()),
                label: "spam".into(),
                score: 0.75,
                triggered: true,
                partial: false,
                start: None,
                end: None,
            }],
            injection: None,
        }],
        tier: Some(tier.into()),
        low_coverage: false,
        coverage: Coverage {
            total: 2,
            read: 1,
            stopped: 1,
            ..Coverage::default()
        },
        policy_revision: "policy-1".into(),
        model_revision: None,
        judge_revision: None,
        secret_id: SubjectSecret::for_try().id().clone(),
    }
}

/// A done result of the screen `step` over `unit`, scoring label 1 at 0.9
/// and firing on nothing.
pub(super) fn screened(unit: Unit, step: &str) -> (Slot, Update) {
    let scores = Classification::new(vec![Prediction::new(1, "fires", 0.9)]);
    screen(
        unit,
        step,
        StepState::Done,
        Some(Value::Classification(scores)),
    )
}

/// A result of the screen `step` over `unit`, skipped by the gate of `by`.
pub(super) fn gated(unit: Unit, step: &str, by: &str) -> (Slot, Update) {
    let by = by.parse().unwrap();
    screen(
        unit,
        step,
        StepState::Skipped(SkipReason::Gated { by }),
        None,
    )
}

/// A screen is named after its model.
fn screen(unit: Unit, step: &str, state: StepState, value: Option<Value>) -> (Slot, Update) {
    let name = step.parse().unwrap();
    let mut result = StepResult::queued(unit, name, step.parse().unwrap(), ValueRef::Input);
    result.state = state;
    result.value = value;
    let slot = Slot::Unit {
        unit,
        step: result.step.clone(),
    };
    (slot, Update::new(&result, None))
}

/// `inner` behind a [`Stalled`] store, reported as shared when `shared`.
pub(super) fn stalled(inner: Arc<dyn Storage>, shared: bool) -> (Arc<dyn Storage>, StallGate) {
    let (store, gate) = if shared {
        Stalled::new_shared(inner)
    } else {
        Stalled::new(inner)
    };
    (Arc::new(store), gate)
}

/// Waits up to 30 seconds for `done`.
pub(super) async fn until(mut done: impl AsyncFnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done().await {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

pub(super) async fn state(store: &dyn Storage, id: &str) -> TaskState {
    store.get_task(id).await.unwrap().unwrap().state
}

/// The task `id` once it finished; fails after 30 seconds.
pub(super) async fn finished(store: &dyn Storage, id: &str) -> Task {
    assert!(
        until(async || state(store, id).await.is_terminal()).await,
        "task {id} never finished"
    );
    store.get_task(id).await.unwrap().unwrap()
}

/// Waits until `scheduler` runs nothing.
pub(super) async fn idle(scheduler: &Scheduler) {
    assert!(
        until(async || scheduler.runs().is_empty()).await,
        "the runs never ended"
    );
}

/// Waits until the run of `id` has marked its task processing.
pub(super) async fn processing(store: &dyn Storage, id: &str) {
    assert!(
        until(async || state(store, id).await == TaskState::Processing).await,
        "task {id} never started"
    );
}
