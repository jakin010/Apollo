//! Shared helpers of the scheduler's tests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use apollo_domain::cancel::CancelToken;
use apollo_domain::place::Place;
use apollo_domain::plan::{Plan, PlanChoice, Stage, Step, ValueRef};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::Slot;
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, WorkClass};
use apollo_domain::{Input, MediaKind};
use apollo_policy::Policy;
use apollo_storage::dto::{
    FreeEnd, Freed, LineQuery, LineStart, NewTask, QueriedLine, TaskInput, WaitingTask,
};
use apollo_storage::store::Storage;
use apollo_storage::{Holder, TaskLease};
use async_trait::async_trait;

use crate::admission::{Admission, JudgePlaces};
use crate::error::EngineError;
use crate::judge::SecretWatch;
use crate::live::Live;
use crate::maintenance::{CleanUp, OwnNode};
use crate::runner::JudgeSecret;
use crate::scheduler::held_claims::HeldGuard;
use crate::scheduler::line::{CanRun, Line, LineRuns, Needs, PreferredPlace, Taken};
use crate::scheduler::run::Run;
use crate::scheduler::run_slots::SlotCounts;
use crate::scheduler::{HeldLease, RunSlot, RunSlots, Scheduler, Start};
use crate::submit::{ClassifySubmission, Content, Submit};
use crate::testing::config::CLASSIFY;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::testing::{plant_judge, secret};
use crate::uploads::Uploads;

pub(super) const NODE: &str = "node-a";
pub(super) const OTHER_NODE: &str = "node-b";
pub(super) const PROCESS: &str = "process-1";
pub(super) const LONG: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_hours(24);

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
/// `scheduler`, under its counts.
pub(super) fn submit_to(store: &Arc<dyn Storage>, live: &Live, scheduler: &Scheduler) -> Submit {
    Submit::new(
        Arc::clone(store),
        Uploads::from_config(&live.config),
        Arc::clone(scheduler.line_counts()),
        NODE,
        PROCESS,
        LONG,
        Arc::new(scheduler.clone()),
    )
}

/// A scheduler on `store` and a submission that hands it the tasks it
/// stores, sharing one admission.
pub(super) fn submit_and_scheduler(
    store: &Arc<dyn Storage>, live: &Arc<Live>,
) -> (Submit, Scheduler) {
    let admission = Admission::default();
    let uploads = Uploads::from_config(&live.config);
    let scheduler = Scheduler::new(
        Arc::clone(store),
        Arc::clone(live),
        admission,
        uploads.dir().to_path_buf(),
        NODE,
        PROCESS,
        LONG,
    );
    (submit_to(store, live, &scheduler), scheduler)
}

/// The plan `classify` over an upload staged for `submit`.
pub(super) async fn image_submission(submit: &Submit) -> ClassifySubmission {
    let staged = submit
        .uploads()
        .stage(MediaKind::Image, ppm(1))
        .await
        .unwrap();
    ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(staged),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    }
}

/// A binary PPM image the tiny vit classifies.
pub(super) fn ppm(seed: u32) -> Vec<u8> {
    let mut bytes = b"P6\n8 8\n255\n".to_vec();
    bytes.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + seed * 101) as u8));
    bytes
}

/// Stores the plan `classify` of `live` as a revision, and the task `id`
/// running it over an upload, held with `lease` (none: it waits) and
/// pinned to `pin`.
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
    plant_task(store, folders, task, DAY, lease, None).await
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
    plant_task(store, folders, task, DAY, lease, pin).await
}

/// [`plant_plan`] for a task nobody holds that has to finish within
/// `deadline` of now; as stored.
pub(super) async fn plant_due(
    store: &dyn Storage, live: &Live, folders: &TinyFolders, id: &str, plan: &str,
    deadline: Duration,
) -> Task {
    let revision = put_plan(store, live, plan).await;
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    plant_task(store, folders, task, deadline, None, None).await;
    let task = store.get_task(id).await.unwrap().unwrap();
    assert!(task.deadline_at.is_some(), "{id} has no deadline");
    task
}

/// Stores `task` over an upload, to end within `max_wait`.
async fn plant_task(
    store: &dyn Storage, folders: &TinyFolders, task: Task, max_wait: Duration,
    lease: Option<&Lease<'_>>, pin: Option<&str>,
) -> Task {
    let path = uploads(folders).join(format!("{}.ppm", task.id));
    std::fs::write(&path, ppm(task.id.len() as u32)).unwrap();
    let input = Input::Bytes {
        path,
        kind: MediaKind::Image,
    };
    let new = NewTask {
        place: task.place.clone(),
        run_on: None,
        max_wait,
        head_start: Duration::ZERO,
        pin: pin.map(str::to_string),
    };
    store
        .store_task(
            &task,
            &TaskInput::new(input),
            None,
            &new,
            lease.map(Lease::as_stored).as_ref(),
        )
        .await
        .unwrap();
    task
}

/// The task `id`, held elsewhere, goes back into the line and another main
/// takes it: every claim it had is gone.
pub(super) async fn take_over(scratch: &Scratch, id: &str) {
    scratch.expire_lease(id, Duration::from_secs(1)).await;
    let store = scratch.store();
    let claims = store.lapsed(None, 10).await.unwrap().tasks;
    let claim = claims.into_iter().find(|t| t.claim.task_id == id);
    let claim = claim.expect("a lapsed claim").claim;
    let freed = Freed::lapsed(claim.place.clone());
    let end = store.free(id, &claim.token, &freed).await.unwrap();
    assert_eq!(end, FreeEnd::Freed);
    assert!(hold(store.as_ref(), id, "other").await.is_some());
}

/// Another main takes the waiting task `id` under `token`; its attempts.
/// `None` when it doesn't wait.
pub(super) async fn hold(store: &dyn Storage, id: &str, token: &str) -> Option<u32> {
    let task = waiting(store)
        .await
        .into_iter()
        .find(|task| task.id == id)?;
    let lease = Lease::new(token, OTHER_NODE, PROCESS, LONG);
    let claim = store.take(&task, &lease.as_stored(), true).await.unwrap();
    claim.map(|claim| claim.attempts)
}

/// The waiting tasks, those tied to a node too.
async fn waiting(store: &dyn Storage) -> Vec<WaitingTask> {
    let line = |place: &Place, class| QueriedLine {
        place: place.clone(),
        class,
        open: true,
        start: LineStart::Start,
    };
    let mut lines = Vec::new();
    for place in [Place::Any, Place::Main] {
        lines.extend([WorkClass::Interactive, WorkClass::Bulk].map(|class| line(&place, class)));
    }
    let pins = vec![NODE.to_string(), OTHER_NODE.to_string()];
    let look = LineQuery {
        page: 100,
        ..LineQuery::first_page(lines, pins, Vec::new())
    };
    let view = store.waiting(&look).await.unwrap();
    view.tasks
}

/// A claim that a test plants with a task.
pub(super) struct Lease<'a> {
    pub(super) token: &'a str,
    holder: Holder,
    ttl: Duration,
}

impl<'a> Lease<'a> {
    pub(super) fn new(token: &'a str, node: &str, process: &str, ttl: Duration) -> Self {
        Self {
            token,
            holder: Holder::Main {
                name: node.into(),
                process: process.into(),
            },
            ttl,
        }
    }

    pub(super) fn as_stored(&self) -> TaskLease<'_> {
        TaskLease {
            token: self.token,
            holder: &self.holder,
            ttl: self.ttl,
        }
    }
}

impl Scheduler {
    /// One look of a new line for each free slot; the tasks it started.
    pub(crate) async fn pass(&self) -> Vec<String> {
        let noted = Arc::new(Noted {
            scheduler: self.clone(),
            started: Mutex::default(),
        });
        let shared = &self.shared;
        let mut line = Line::new(
            Arc::clone(&shared.store),
            Arc::clone(&noted) as Arc<dyn LineRuns>,
            self.run_slots.clone(),
            &shared.node,
            &shared.process,
            shared.lease_ttl,
        );
        line.wake_up().await;
        std::mem::take(&mut *noted.started.lock().unwrap())
    }

    /// Its reloads and its stop write through `node`.
    pub(crate) fn keep_node(&self, node: &Arc<OwnNode>) {
        assert!(self.shared.own_node.set(Arc::clone(node)).is_ok());
    }

    /// One pass of a new clean-up.
    pub(crate) async fn clean_up_once(&self) {
        let shared = &self.shared;
        let mut clean_up = CleanUp::new(
            Arc::clone(&shared.store),
            Arc::new(self.clone()),
            self.contact(),
            &shared.node,
            &shared.process,
            shared.lease_ttl,
        );
        clean_up.pass().await;
    }

    /// The claim `token` on `id`, whose write was sent at `sent`, held as a run
    /// holds it.
    pub(crate) fn hold_claim(&self, id: &str, token: &str, sent: Instant) -> HeldGuard {
        let freed = Freed::given_back(Place::Any);
        let lease = HeldLease::new(id, token.into(), sent, freed, CancelToken::new());
        let entered = self.shared.claims.enter(Arc::new(lease));
        entered.expect("the scheduler stops")
    }

    /// A run of the interactive task `id` that isn't started, under the claim
    /// `token`.
    pub(super) fn begun(&self, id: &str, token: &str) -> Run {
        let freed = Freed::given_back(Place::Any);
        let lease = HeldLease::new(id, token.into(), Instant::now(), freed, CancelToken::new());
        let models = ["vit".to_string()];
        let run = self.begin_run(
            &Arc::new(lease),
            WorkClass::Interactive,
            None,
            Start::with_models(&models),
        );
        run.expect("the scheduler stops")
    }
}

impl RunSlots {
    /// A slot of `class`, taken as at a submit.
    pub(crate) fn taken_for(&self, class: WorkClass) -> RunSlot {
        let slot = self.reserve().expect("a free slot");
        slot.into_slot(class).ok().expect("a slot of the class")
    }
}

impl SlotCounts {
    /// `(total, busy)` of both classes together.
    pub(crate) fn both(self) -> (usize, usize) {
        (self.total, self.interactive + self.bulk)
    }
}

/// A scheduler that notes the tasks its line started.
struct Noted {
    scheduler: Scheduler,
    started: Mutex<Vec<String>>,
}

#[async_trait]
impl LineRuns for Noted {
    async fn can_run(&self, task: &WaitingTask, needs: &mut Needs) -> Result<CanRun, EngineError> {
        LineRuns::can_run(&self.scheduler, task, needs).await
    }

    fn takes_work(&self) -> bool {
        self.scheduler.takes_work()
    }

    async fn stopped(&self) {
        LineRuns::stopped(&self.scheduler).await;
    }

    fn preferred(&self) -> Vec<PreferredPlace> {
        self.scheduler.preferred()
    }

    fn run(&self, taken: Taken) {
        self.started.lock().unwrap().push(taken.task.id.clone());
        LineRuns::run(&self.scheduler, taken);
    }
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

/// A scheduler for `node` that has been in touch with the database for a
/// whole lease: its clean-up frees lapsed claims.
pub(super) fn settled(
    store: Arc<dyn Storage>, live: &Arc<Live>, folders: &TinyFolders, node: &str,
) -> Scheduler {
    let scheduler = scheduler(store, live, folders, node, LONG);
    scheduler.contact().connected_since(Instant::now() - LONG);
    assert!(scheduler.settled());
    scheduler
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
    scheduler.with_judge_secret(Some(JudgeSecret::new(secret, watch)))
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
    plant_judge(
        store,
        id,
        Some("profiles"),
        &revision,
        lease.map(Lease::as_stored).as_ref(),
    )
    .await;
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
