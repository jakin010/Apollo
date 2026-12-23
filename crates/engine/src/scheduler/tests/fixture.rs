//! Shared helpers of the scheduler's tests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::plan::{Plan, Stage, Step, ValueRef};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::Slot;
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, WorkClass};
use apollo_domain::{Input, MediaKind};
use apollo_policy::Policy;
use apollo_storage::dto::{NewJudge, TaskInput};
use apollo_storage::store::Storage;
use apollo_storage::{ClaimMode, Lease};

use crate::admission::{Admission, JudgePlaces};
use crate::judge::SecretWatch;
use crate::live::Live;
use crate::runner::RunServices;
use crate::scheduler::takeover::MAX_RESUME_ATTEMPTS;
use crate::scheduler::{RunLease, Scheduler};
use crate::submit::Submit;
use crate::testing::config::{CLASSIFY, JUDGED};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::testing::{plant_judge, secret};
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

pub(super) fn uploads(folders: &TinyFolders) -> PathBuf {
    let dir = folders.dir().join("uploads");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn scheduler(
    store: Arc<dyn Storage>, live: &Arc<Live>, folders: &TinyFolders, node: &str, ttl: Duration,
) -> Scheduler {
    Scheduler::new(
        store,
        Arc::clone(live),
        Admission::default(),
        uploads(folders),
        node,
        PROCESS,
        ttl,
    )
}

/// A submission that stores its tasks through `store` and hands them to
/// `scheduler`, sharing its admission.
pub(super) fn submit_to(store: &Arc<dyn Storage>, live: &Live, scheduler: &Scheduler) -> Submit {
    Submit::new(
        Arc::clone(store),
        Uploads::from_config(&live.config),
        scheduler.admission().clone(),
        NODE,
        PROCESS,
        LONG,
        Arc::new(scheduler.clone()),
    )
}

/// A binary PPM image the tiny vit classifies.
pub(super) fn ppm(seed: u32) -> Vec<u8> {
    let mut bytes = b"P6\n8 8\n255\n".to_vec();
    bytes.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + seed * 101) as u8));
    bytes
}

/// Stores the plan `classify` of `live` as a revision, and the task `id`
/// running it over an upload, claimed with `lease` (none: nobody holds it)
/// and pinned to `pin`.
pub(super) async fn plant(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, lease: Option<&Lease<'_>>,
    pin: Option<&str>,
) -> Task {
    plant_plan(store, live, folders, id, "classify", lease, pin).await
}

/// Stores the plan `plan` of `live` as a revision, and the task `id`
/// running it, as [`plant`] does.
pub(super) async fn plant_plan(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, plan: &str,
    lease: Option<&Lease<'_>>, pin: Option<&str>,
) -> Task {
    let revision = put_plan(store, live, plan).await;
    plant_revision(store, folders, id, &revision, lease, pin).await
}

/// [`plant`] for a bulk task, pinned to no node.
pub(super) async fn plant_bulk(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, lease: Option<&Lease<'_>>,
) -> Task {
    let revision = put_plan(store, live, "classify").await;
    let task = Task {
        class: WorkClass::Bulk,
        ..Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None)
    };
    plant_task(store, folders, task, None, lease, None).await
}

/// Stores the plan `plan` of `live` and returns its revision.
async fn put_plan(store: &dyn Storage, live: &Live, plan: &str) -> String {
    let plan = live.catalog.plan(plan).unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    revision
}

/// The task `id` running the revision `revision`, which may not be stored.
pub(super) async fn plant_revision(
    store: &dyn Storage, folders: &TinyFolders, id: &str, revision: &str,
    lease: Option<&Lease<'_>>, pin: Option<&str>,
) -> Task {
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    plant_task(store, folders, task, None, lease, pin).await
}

/// [`plant_plan`] for a task nobody holds that has to finish within
/// `deadline` of now; as stored.
pub(super) async fn plant_due(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, plan: &str,
    deadline: Duration,
) -> Task {
    let revision = put_plan(store, live, plan).await;
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    let secret = SubjectSecret::for_try();
    let due = NewJudge {
        subject_key_hash: secret.subject_key_hash("user-1"),
        secret_id: secret.id().clone(),
        deadline,
        refs: Vec::new(),
    };
    plant_task(store, folders, task, Some(&due), None, None).await;
    let task = store.get_task(id).await.unwrap().unwrap();
    assert!(task.deadline_at.is_some(), "{id} has no deadline");
    task
}

/// Stores `task` over an upload, with the deadline of `judge`.
async fn plant_task(
    store: &dyn Storage, folders: &TinyFolders, task: Task, judge: Option<&NewJudge>,
    lease: Option<&Lease<'_>>, pin: Option<&str>,
) -> Task {
    let path = uploads(folders).join(format!("{}.ppm", task.id));
    std::fs::write(&path, ppm(task.id.len() as u32)).unwrap();
    let input = Input::Bytes {
        path,
        kind: MediaKind::Image,
    };
    store
        .create_task(&task, &TaskInput::new(input), judge, lease, pin)
        .await
        .unwrap();
    task
}

/// Another node takes the claim on `id` over.
pub(super) async fn take_over(store: &dyn Storage, id: &str) {
    let other = Lease::new("other", OTHER_NODE, PROCESS, LONG);
    let claim = store
        .claim_task(id, &other, ClaimMode::Force, Duration::from_secs(600))
        .await
        .unwrap();
    assert!(claim.is_some(), "{id} can't be taken over");
}

/// Holders crash after claiming `id`, one after the other, until the next
/// claim is one too many.
pub(super) async fn crash_too_often(store: &dyn Storage, id: &str) {
    for n in 1..=MAX_RESUME_ATTEMPTS {
        let token = format!("crash-{n}");
        let lease = Lease::new(&token, OTHER_NODE, PROCESS, LONG);
        let claim = store
            .claim_task(id, &lease, ClaimMode::Force, Duration::from_secs(600))
            .await
            .unwrap();
        assert_eq!(claim.expect("the claim").attempts, n);
    }
}

/// The run of `id`, once it waits for the slot another run holds.
pub(super) async fn waiting_for_slot(scheduler: &Scheduler, id: &str) -> Arc<RunLease> {
    assert_eq!(scheduler.claim_pass().await.unwrap(), [id]);
    let slots = scheduler.run_slots();
    assert!(
        until(Duration::from_secs(30), || slots.snapshot().both()
            == (1, 1, 1))
        .await,
        "the run never waited for a slot"
    );
    scheduler.run_of(id).expect("the run")
}

/// Waits up to `limit` for `done`.
pub(super) async fn until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

/// The task `id` once it finished; fails after 30 seconds.
pub(super) async fn finished(store: &dyn Storage, id: &str) -> Task {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let task = store.get_task(id).await.unwrap().unwrap();
        if task.state.is_terminal() {
            return task;
        }
        assert!(Instant::now() < deadline, "task {id} never finished");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until `scheduler` runs nothing.
pub(super) async fn idle(scheduler: &Scheduler) {
    assert!(
        until(Duration::from_secs(30), || scheduler.runs().is_empty()).await,
        "the runs never ended"
    );
}

/// The states of `id`'s stored results, by step.
pub(super) async fn result_states(store: &dyn Storage, id: &str) -> BTreeMap<String, StepState> {
    store
        .results(id)
        .await
        .unwrap()
        .into_iter()
        .map(|(Slot::Unit { step, .. }, update)| (step.to_string(), update.state))
        .collect()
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

/// The scratch store as a database several instances share: SurrealDB as
/// it is, SQLite reported as shared, so claims take only the tasks nobody
/// holds, as on SurrealDB.
pub(super) fn shared_store(scratch: &Scratch) -> (Arc<dyn Storage>, StallGate) {
    stalled(scratch.store(), true)
}

/// The tiny vit's snapshot with the plan `classify`, webhooks on,
/// shared, and its folders.
pub(super) fn tiny_with_webhooks() -> (Arc<Live>, TinyFolders) {
    TinyLive::new(CLASSIFY).with_webhooks().into_shared()
}

/// The claim of an instance that crashed while running the task.
pub(super) const CRASHED: &str = "crashed";

/// Another node's process that held its tasks and stopped renewing them.
pub(super) fn crashed() -> Lease<'static> {
    Lease::new(CRASHED, OTHER_NODE, "process-0", LONG)
}

/// The pin's grace of a scheduler with a [`LONG`] lease, and a minute.
pub(super) const PAST_THE_GRACE: Duration = Duration::from_secs(60 * 10 + 60);

/// A scheduler for `node` that has been in touch with the database for a
/// whole lease: its passes take lapsed leases over.
pub(super) fn settled(
    store: Arc<dyn Storage>, live: &Arc<Live>, folders: &TinyFolders, node: &str,
) -> Scheduler {
    let scheduler = scheduler(store, live, folders, node, LONG);
    scheduler.connected_since(Instant::now() - LONG);
    assert!(scheduler.settled());
    scheduler
}

/// Takes the only place for work of each of `classes`, as the running tasks
/// `interactive` and `bulk`.
pub(super) fn fill(admission: &Admission, live: &Live, classes: &[WorkClass]) {
    for &class in classes {
        let place = admission.admit(live, class, &[]).unwrap();
        admission.hold(class.as_str(), place);
    }
}

/// A snapshot of `config` with one place for each class of work.
pub(super) fn one_place_each(config: &str) -> (Arc<Live>, TinyFolders) {
    let mut tiny = TinyLive::new(&format!("[app]\nmax_pending = 1\n{config}"));
    tiny.live.max_pending_bulk = 1;
    tiny.into_shared()
}

/// Stores the task `id` of `class`, running `live`'s plan `classify`, whose
/// holder crashed and whose lease lapsed a second ago: within the grace.
pub(super) async fn plant_lapsed(
    scratch: &Scratch, live: &Live, folders: &TinyFolders, id: &str, class: WorkClass,
) {
    let store = scratch.store();
    match class {
        WorkClass::Interactive => {
            plant(store.as_ref(), live, folders, id, Some(&crashed()), None).await
        }
        WorkClass::Bulk => plant_bulk(store.as_ref(), live, folders, id, Some(&crashed())).await,
    };
    scratch.expire_lease(id, Duration::from_secs(1)).await;
}

/// The revision a [`plant_lapsed_judge`] task names, which isn't stored.
const POLICY: &str = "policy-1";

/// A snapshot whose judge `profiles` has one place, and whose plan `classify`
/// runs the tiny vit.
pub(super) fn one_judge_place() -> (Arc<Live>, TinyFolders) {
    TinyLive::new(&format!("{JUDGED}\nmax_queued = 1\n")).into_shared()
}

/// Stores the task `id` of `judge`, whose holder crashed and whose lease
/// lapsed `ago`.
pub(super) async fn plant_lapsed_judge(scratch: &Scratch, id: &str, judge: &str, ago: Duration) {
    let store = scratch.store();
    plant_judge(store.as_ref(), id, Some(judge), POLICY, Some(&crashed())).await;
    scratch.expire_lease(id, ago).await;
}

/// The subject secret `secret(fill)` of an instance and its watch, after the
/// first read. The first one on a database has the accepted secret.
pub(super) async fn watched_secret(
    store: Arc<dyn Storage>, fill: &str,
) -> (SubjectSecret, Arc<SecretWatch>) {
    let secret = secret(fill);
    let watch = SecretWatch::new(secret.id().clone(), store, NODE, LONG);
    watch.refresh().await.unwrap();
    (secret, Arc::new(watch))
}

/// `scheduler`, running judges under `secret`.
pub(super) fn judging(
    scheduler: Scheduler, (secret, watch): (SubjectSecret, Arc<SecretWatch>),
) -> Scheduler {
    let services = RunServices::default().with_subject_secret(Some(secret), Some(watch));
    scheduler.with_services(services)
}

/// Takes one place of the judge `profiles`, as the running task `judge`.
pub(super) fn fill_judge(admission: &Admission, live: &Live) {
    let name = "profiles".parse().unwrap();
    let judge = live.judges.get(&name).unwrap();
    admission.hold("judge", admission.admit_judge(live, &name, &judge).unwrap());
}

/// The places of the judge `profiles`.
pub(super) fn places(scheduler: &Scheduler) -> JudgePlaces {
    let taken = scheduler.admission().taken();
    taken.of_judge(&"profiles".parse().unwrap())
}

/// The deadline misses of `live`'s judge `profiles`.
pub(super) fn misses(live: &Live) -> u64 {
    let judge = live.judges.get(&"profiles".parse().unwrap()).unwrap();
    judge.cell.deadline_misses()
}

/// The unfinished tasks of the judge `profiles`.
pub(super) fn judged(scheduler: &Scheduler) -> usize {
    places(scheduler).held
}

/// Stores `policy`, and the task `id` of the judge `profiles` over the field
/// `bio` pinned to it, claimed with `lease` (none: nobody holds it).
pub(super) async fn plant_pinned_judge(
    store: &dyn Storage, id: &str, policy: &Policy, lease: Option<&Lease<'_>>,
) {
    let revision = policy.revision();
    let json = policy.to_json();
    store
        .put_revision(&revision, json.as_bytes())
        .await
        .unwrap();
    plant_judge(store, id, Some("profiles"), &revision, lease).await;
}

/// The policy of `live`'s judge `profiles`, screening with `models` one after
/// the other. They need not be configured.
pub(super) fn screened_by(live: &Live, models: &[&str]) -> Policy {
    let judge = live.judges.get(&"profiles".parse().unwrap()).unwrap();
    let mut policy = judge.policy().unwrap().clone();
    let stage = |model: &&str| Stage {
        steps: vec![Step {
            name: model.parse().unwrap(),
            model: model.parse().unwrap(),
            from: ValueRef::Input,
            stop_if: None,
        }],
    };
    policy.screens = Plan {
        stages: models.iter().map(stage).collect(),
    };
    policy
}
