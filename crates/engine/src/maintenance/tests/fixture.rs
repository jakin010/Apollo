//! Mains on one database with their clean-up and their row, and tasks in the
//! line.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::plan::{Plan, Stage, Step, ValueRef};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::Unit;
use apollo_domain::subject::Subject;
use apollo_domain::task::{RunProfile, StepResult, StepState, Task, TaskKind, WorkClass};
use apollo_domain::{Input, MediaKind, TaskError, TaskState};
use apollo_storage::dto::{FreeEnd, Freed, NewJudge, NewTask, TaskInput, Update, WaitingTask};
use apollo_storage::store::Storage;
use apollo_storage::{Fence, Holder, TaskLease};

use super::super::clean_up::CleanUp;
use super::super::own_node::OwnNode;
use crate::admission::Admission;
use crate::lifecycle::Lifecycle;
use crate::live::Live;
use crate::metrics::Metrics;
use crate::scheduler::{Contact, Scheduler};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::recorder::Recorder;
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::webhook::OutboxDelivery;

pub(super) const SECOND: Duration = Duration::from_secs(1);
pub(super) const MINUTE: Duration = Duration::from_secs(60);
pub(super) const HOUR: Duration = Duration::from_secs(3600);

/// `[database].lease_secs`.
pub(super) const LEASE: Duration = Duration::from_secs(30);

pub(super) struct Main {
    pub(super) clean_up: CleanUp,
    pub(super) node: Arc<OwnNode>,
    pub(super) scheduler: Scheduler,
    pub(super) live: Arc<Live>,
    pub(super) contact: Arc<Contact>,
    pub(super) gate: StallGate,
    store: Arc<dyn Storage>,
    _folders: TinyFolders,
}

impl Main {
    /// The main `name` in its process `<name>-1`, in touch with the database
    /// for an hour. Its finishes leave their events to others.
    pub(super) fn new(scratch: &Scratch, name: &str, config: &str) -> Self {
        Self::on(Stalled::new(scratch.store()), name, config)
    }

    /// [`Main::new`] on a database that says it is shared, SQLite too.
    pub(super) fn shared(scratch: &Scratch, name: &str, config: &str) -> Self {
        Self::on(Stalled::new_shared(scratch.store()), name, config)
    }

    fn on((store, gate): (Stalled, StallGate), name: &str, config: &str) -> Self {
        let (live, folders) = TinyLive::new(config).with_webhooks().into_shared();
        let store: Arc<dyn Storage> = Arc::new(store);
        let process = format!("{name}-1");
        let scheduler = Scheduler::new(
            Arc::clone(&store),
            Arc::clone(&live),
            Admission::default(),
            folders.dir().to_path_buf(),
            name,
            &process,
            LEASE,
        );
        let contact = scheduler.contact();
        contact.connected_since(Instant::now() - HOUR);
        let node = OwnNode::new(
            Arc::clone(&store),
            Arc::clone(&contact),
            scheduler.live_cell(),
            name,
            &process,
            LEASE,
        );
        let clean_up = Self::clean_up_of(&store, &scheduler);
        Self {
            clean_up,
            node: Arc::new(node),
            scheduler,
            live,
            contact,
            gate,
            store,
            _folders: folders,
        }
    }

    /// Writes its row, which each reload changes from then on.
    pub(super) async fn start_node(&self) {
        self.scheduler.keep_node(&self.node);
        self.node.start().await.unwrap();
    }

    fn clean_up_of(store: &Arc<dyn Storage>, scheduler: &Scheduler) -> CleanUp {
        let (name, process) = scheduler.holder().split_once('/').unwrap();
        let runs = Arc::new(scheduler.clone());
        let contact = scheduler.contact();
        CleanUp::new(Arc::clone(store), runs, contact, name, process, LEASE)
    }

    /// Forgets what its clean-up has seen, as a new process has.
    pub(super) fn begin_anew(&mut self) {
        self.clean_up = Self::clean_up_of(&self.store, &self.scheduler);
    }

    /// Its finishes send their events to `sink`.
    pub(super) fn deliver_to(&mut self, sink: Arc<Recorder>) {
        let outbox = OutboxDelivery::new(
            Arc::clone(&self.store),
            sink,
            self.scheduler.holder(),
            LEASE,
            Lifecycle::new(),
            self.scheduler.contact(),
            Arc::new(Metrics::new()),
        );
        self.scheduler = self.scheduler.clone().with_outbox(outbox);
        self.begin_anew();
    }

    /// Passes until one leaves nothing.
    pub(super) async fn clean(&mut self) {
        while self.clean_up.pass().await {}
    }

    /// The judge `profiles` counted these: failed, cancelled, deadline misses.
    pub(super) fn counts(&self) -> (u64, u64, u64) {
        let judge = self.live.judges.get(&"profiles".parse().unwrap()).unwrap();
        let cell = &judge.cell;
        (cell.failed(), cell.cancelled(), cell.deadline_misses())
    }

    /// The calls of `name` that reached the store so far.
    pub(super) fn calls(&self, name: &str) -> usize {
        let lines = self.gate.lines();
        lines.iter().filter(|line| *line == name).count()
    }
}

/// A Classify to put into the line, or with [`Waits::judge`] a judge's task.
pub(super) struct Waits {
    task: Task,
    input: TaskInput,
    pin: Option<String>,
}

impl Waits {
    /// Interactive work of the revision `r`, which isn't stored, for anyone.
    pub(super) fn new(id: &str) -> Self {
        Self {
            task: Task::new(id, TaskKind::Classify, "r", RunProfile::Normal, None),
            input: TaskInput::new(Input::Text("a text".into())),
            pin: None,
        }
    }

    pub(super) fn judge(id: &str, judge: &str) -> Self {
        let mut waits = Self::new(id);
        waits.task.kind = TaskKind::Judge;
        waits.task.class = WorkClass::Bulk;
        waits.task.judge = Some(judge.parse().unwrap());
        waits.input = TaskInput::new(Subject::default());
        waits
    }

    pub(super) fn of(mut self, revision: &str) -> Self {
        self.task.revision = revision.to_string();
        self
    }

    pub(super) fn tied(mut self, main: &str, input: Input) -> Self {
        self.pin = Some(main.to_string());
        self.input = TaskInput::new(input);
        self
    }

    pub(super) async fn put(self, store: &dyn Storage) {
        let place = match self.task.kind {
            TaskKind::Classify => Place::Any,
            TaskKind::Judge => Place::Main,
        };
        let secret = SubjectSecret::for_try();
        let judge = (self.task.kind == TaskKind::Judge).then(|| NewJudge {
            subject_key_hash: secret.subject_key_hash("user-1"),
            secret_id: secret.id().clone(),
            deadline: HOUR,
            refs: Vec::new(),
        });
        let new = NewTask {
            place,
            run_on: None,
            max_wait: HOUR,
            head_start: Duration::ZERO,
            pin: self.pin,
        };
        store
            .store_task(&self.task, &self.input, judge.as_ref(), &new, None)
            .await
            .unwrap();
    }
}

pub(super) fn upload() -> Input {
    Input::Bytes {
        path: "elsewhere".into(),
        kind: MediaKind::Image,
    }
}

/// The waiting task `id` as a look shows it.
async fn row(store: &dyn Storage, id: &str) -> WaitingTask {
    let revision = store.get_task(id).await.unwrap().unwrap().revision;
    let found = store.waiting_of(&revision, None, 1000).await.unwrap();
    let mut tasks = found.tasks.into_iter();
    tasks.find(|task| task.id == id).expect("a waiting task")
}

pub(super) fn main_holder(name: &str) -> Holder {
    Holder::Main {
        name: name.into(),
        process: format!("{name}-1"),
    }
}

pub(super) fn helper() -> Holder {
    Holder::Helper {
        name: "gpu-1".into(),
        session: "s1".into(),
    }
}

/// `holder` takes the task and begins. The token is the id.
pub(super) async fn hold(store: &dyn Storage, id: &str, holder: &Holder) {
    let lease = TaskLease {
        token: id,
        holder,
        ttl: LEASE,
    };
    let task = row(store, id).await;
    store.take(&task, &lease, true).await.unwrap().unwrap();
    assert!(store.start(id, id).await.unwrap());
}

/// Main `main-b` holds the task, and its claim ran out a second ago.
pub(super) async fn lapse(scratch: &Scratch, id: &str) {
    hold(scratch.store().as_ref(), id, &main_holder("main-b")).await;
    scratch.expire_lease(id, SECOND).await;
}

/// Two holders of the task crash.
pub(super) async fn crash_twice(store: &dyn Storage, id: &str) {
    for _ in 0..2 {
        hold(store, id, &main_holder("main-b")).await;
        let end = store.free(id, id, &Freed::dropped(Place::Any)).await;
        assert_eq!(end.unwrap(), FreeEnd::Freed);
    }
}

/// The holder of the task stores that the step of `model` is over.
pub(super) async fn progress(store: &dyn Storage, id: &str, model: &str) {
    let name = || model.parse().unwrap();
    let mut result = StepResult::queued(
        Unit::Part(0),
        name(),
        model.parse().unwrap(),
        ValueRef::Input,
    );
    result.state = StepState::Failed;
    result.error = Some(TaskError::inference("broken"));
    let results = [(result.slot(), Update::new(&result, None))];
    let written = store.write_batch(id, Fence::Claim(id), &results).await;
    assert!(written.unwrap());
}

/// Stores a plan with a stage for each of `models`; its revision.
pub(super) async fn put_stages(store: &dyn Storage, models: &[&str]) -> String {
    let stage = |model: &&str| Stage {
        steps: vec![Step {
            name: model.parse().unwrap(),
            model: model.parse().unwrap(),
            from: ValueRef::Input,
            stop_if: None,
        }],
    };
    let plan = Plan {
        stages: models.iter().map(stage).collect(),
    };
    let revision = models.join("-");
    let bytes = serde_json::to_vec(&plan).unwrap();
    store.put_revision(&revision, &bytes).await.unwrap();
    revision
}

pub(super) async fn state(store: &dyn Storage, id: &str) -> TaskState {
    store.get_task(id).await.unwrap().unwrap().state
}

/// How the task ended: its state and error. Checks that it has one FINISHED
/// event, of that state.
pub(super) async fn ended(store: &dyn Storage, id: &str) -> (TaskState, Option<TaskError>) {
    let task = store.get_task(id).await.unwrap().unwrap();
    let events = store.pending_events().await.unwrap();
    let events = events.iter().filter(|event| event.task_id == id);
    let events: Vec<_> = events.map(|event| event.state).collect();
    assert_eq!(events, [task.state], "{id}: its FINISHED events");
    (task.state, task.error)
}

/// The states of the stored tasks, by id.
pub(super) async fn states(store: &dyn Storage, ids: &[&str]) -> BTreeMap<String, TaskState> {
    let mut states = BTreeMap::new();
    for id in ids {
        states.insert((*id).to_string(), state(store, id).await);
    }
    states
}
