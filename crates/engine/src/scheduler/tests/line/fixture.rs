use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_domain::place::Place;
use apollo_domain::task::{RunProfile, Task, TaskKind, WorkClass};
use apollo_domain::{Input, MediaKind};
use apollo_storage::dto::{
    Claim, FreeEnd, Freed, LineQuery, LineStart, NewTask, QueriedLine, TaskInput, WaitingTask,
};
use apollo_storage::store::Storage;
use apollo_storage::{Holder, TaskLease};
use async_trait::async_trait;
use tokio::sync::watch;

use super::super::fixture::{LONG, NODE, OTHER_NODE, PROCESS, stalled};
use crate::error::EngineError;
use crate::scheduler::Scheduler;
use crate::scheduler::line::{CanRun, Line, LineRuns, Needs, PreferredPlace, Taken};
use crate::scheduler::model_counts::ModelHold;
use crate::scheduler::run_slots::RunSlots;
use crate::testing::stalled::StallGate;
use crate::testing::store::Scratch;

/// The answer of a [`Runs`] for the tasks of a revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Can {
    NotUntilChange,
    NotNow,
}

/// A main that keeps what its line gives it. It can run every task, except
/// those whose revision [`Runs::cant`] names.
pub(super) struct Runs {
    cant: Mutex<HashMap<String, Can>>,
    asked: Mutex<Vec<String>>,
    taken: Mutex<Vec<Taken>>,
    preferred: Mutex<Vec<PreferredPlace>>,
    taking: watch::Sender<bool>,
    stopped: watch::Sender<bool>,
    /// Answers whether a task can run, if set.
    scheduler: Option<Scheduler>,
}

impl Runs {
    fn new(scheduler: Option<Scheduler>) -> Self {
        Self {
            cant: Mutex::default(),
            asked: Mutex::default(),
            taken: Mutex::default(),
            preferred: Mutex::default(),
            taking: watch::channel(true).0,
            stopped: watch::channel(false).0,
            scheduler,
        }
    }

    pub(super) fn cant(&self, revision: &str, can: Can) {
        let mut cant = self.cant.lock().unwrap();
        cant.insert(revision.to_string(), can);
    }

    pub(super) fn can(&self, revision: &str) {
        self.cant.lock().unwrap().remove(revision);
    }

    pub(super) fn prefer(&self, name: &str, open: bool) {
        *self.preferred.lock().unwrap() = vec![PreferredPlace {
            name: name.parse().unwrap(),
            open,
        }];
    }

    pub(super) fn forget_preferred(&self) {
        self.preferred.lock().unwrap().clear();
    }

    /// The tasks it was asked about since the last time this was asked.
    pub(super) fn take_asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    /// The tasks it runs, in the order they were taken.
    pub(super) fn running(&self) -> Vec<String> {
        let taken = self.taken.lock().unwrap();
        taken.iter().map(|taken| taken.task.id.clone()).collect()
    }

    /// The runs end, and give their slots back.
    pub(super) fn end(&self) -> Vec<Taken> {
        std::mem::take(&mut *self.taken.lock().unwrap())
    }

    pub(super) fn takes(&self, taking: bool) {
        self.taking.send_replace(taking);
    }

    pub(super) fn stop(&self) {
        self.taking.send_replace(false);
        self.stopped.send_replace(true);
    }
}

#[async_trait]
impl LineRuns for Runs {
    async fn can_run(&self, task: &WaitingTask, needs: &mut Needs) -> Result<CanRun, EngineError> {
        self.asked.lock().unwrap().push(task.id.clone());
        if let Some(scheduler) = &self.scheduler {
            return scheduler.can_run(task, needs).await;
        }
        let cant = self.cant.lock().unwrap().get(&task.revision).copied();
        Ok(match cant {
            None => CanRun::Yes(ModelHold::default()),
            Some(Can::NotUntilChange) => CanRun::NotUntilChange,
            Some(Can::NotNow) => CanRun::NotNow,
        })
    }

    fn takes_work(&self) -> bool {
        *self.taking.borrow()
    }

    async fn stopped(&self) {
        let mut stopped = self.stopped.subscribe();
        let _ = stopped.wait_for(|stopped| *stopped).await;
    }

    fn preferred(&self) -> Vec<PreferredPlace> {
        self.preferred.lock().unwrap().clone()
    }

    fn run(&self, taken: Taken) {
        self.taken.lock().unwrap().push(taken);
    }
}

/// A main with its line, on a store that counts its calls.
pub(super) struct Main {
    pub(super) line: Line,
    pub(super) runs: Arc<Runs>,
    pub(super) slots: RunSlots,
    pub(super) store: Arc<dyn Storage>,
    pub(super) gate: StallGate,
}

impl Main {
    /// One with `slots` slots, half of them for bulk work at most.
    pub(super) fn new(scratch: &Scratch, slots: u32) -> Self {
        Self::named(NODE, scratch, slots, LONG)
    }

    pub(super) fn named(name: &str, scratch: &Scratch, slots: u32, ttl: Duration) -> Self {
        let (store, gate) = stalled(scratch.store(), false);
        Self::build(name, store, gate, slots, ttl, None)
    }

    /// One whose `scheduler` on `store` says what it can run.
    pub(super) fn of(
        scheduler: Scheduler, store: Arc<dyn Storage>, gate: StallGate, slots: u32,
    ) -> Self {
        Self::build(NODE, store, gate, slots, LONG, Some(scheduler))
    }

    fn build(
        name: &str, store: Arc<dyn Storage>, gate: StallGate, slots: u32, ttl: Duration,
        scheduler: Option<Scheduler>,
    ) -> Self {
        let runs = Arc::new(Runs::new(scheduler));
        let slots = RunSlots::new(slots, slots / 2);
        let asked = Arc::clone(&runs) as Arc<dyn LineRuns>;
        let line = Line::new(Arc::clone(&store), asked, slots.clone(), name, PROCESS, ttl);
        Self {
            line,
            runs,
            slots,
            store,
            gate,
        }
    }

    /// One wake-up; what it took.
    pub(super) async fn wake_up(&mut self) -> Vec<String> {
        let before = self.runs.running().len();
        self.line.wake_up().await;
        self.runs.running().split_off(before)
    }

    /// The calls of `name` that reached the store so far.
    pub(super) fn calls(&self, name: &str) -> usize {
        self.gate
            .lines()
            .iter()
            .filter(|line| *line == name)
            .count()
    }

    /// [`Main::assert_all_free`], and deletes the tasks `ids`, so another main
    /// can start on the same database.
    pub(super) async fn assert_ends(&mut self, ids: &[&str]) {
        self.line.wake_up().await;
        self.runs.end();
        self.runs.takes(false);
        self.line.wake_up().await;
        self.assert_all_free();
        for id in ids {
            self.store.delete_task(id).await.unwrap();
        }
    }

    /// Checks that no slot is held, reserved or kept closed once the runs have
    /// ended.
    pub(super) fn assert_all_free(&self) {
        self.runs.end();
        let total = self.slots.snapshot().total;
        let reserved: Vec<_> = (0..total).map_while(|_| self.slots.reserve()).collect();
        assert_eq!(reserved.len(), total, "a slot is lost");
    }
}

/// The place and class of each line that a look started at the start of.
pub(super) fn from_the_start(main: &Main) -> Vec<(Place, WorkClass)> {
    let looks = main.gate.take_looks();
    looks
        .into_iter()
        .flat_map(|look| look.lines)
        .filter(|line| line.start == LineStart::Start)
        .map(|QueriedLine { place, class, .. }| (place, class))
        .collect()
}

/// A task to put into the line.
pub(super) struct Waits {
    id: String,
    class: WorkClass,
    place: Place,
    revision: String,
    head_start: Duration,
}

impl Waits {
    /// Interactive work of the revision `r` for anyone.
    pub(super) fn new(id: &str) -> Self {
        Self {
            id: id.to_string(),
            class: WorkClass::Interactive,
            place: Place::Any,
            revision: "r".to_string(),
            head_start: Duration::ZERO,
        }
    }

    pub(super) fn bulk(id: &str) -> Self {
        Self {
            class: WorkClass::Bulk,
            ..Self::new(id)
        }
    }

    pub(super) fn at(self, place: Place) -> Self {
        Self { place, ..self }
    }

    pub(super) fn of(self, revision: &str) -> Self {
        Self {
            revision: revision.to_string(),
            ..self
        }
    }

    pub(super) fn head_start(self, head_start: Duration) -> Self {
        Self { head_start, ..self }
    }

    pub(super) async fn put(self, store: &dyn Storage) {
        let task = Task {
            class: self.class,
            ..Task::new(
                &self.id,
                TaskKind::Classify,
                &self.revision,
                RunProfile::Normal,
                None,
            )
        };
        let input = TaskInput::new(Input::Bytes {
            path: "gone".into(),
            kind: MediaKind::Image,
        });
        let new = NewTask {
            place: self.place,
            run_on: None,
            max_wait: Duration::from_secs(3600),
            head_start: self.head_start,
            pin: None,
        };
        store
            .store_task(&task, &input, None, &new, None)
            .await
            .unwrap();
    }

    /// [`Waits::put`], accepted `ago`.
    pub(super) async fn put_ago(self, scratch: &Scratch, ago: Duration) {
        let id = self.id.clone();
        self.put(scratch.store().as_ref()).await;
        scratch.set_queued_at(&id, ago).await;
    }

    /// [`Waits::put_ago`], and no look names it as one that entered lately.
    pub(super) async fn put_unnamed(self, scratch: &Scratch, ago: Duration) {
        let id = self.id.clone();
        self.put_ago(scratch, ago).await;
        scratch.expire_lease(&id, LONG).await;
    }
}

pub(super) const SECOND: Duration = Duration::from_secs(1);

/// The row of the waiting task `id`, which anyone may run.
pub(super) async fn row(store: &dyn Storage, id: &str) -> WaitingTask {
    let line = |place: &Place, class| QueriedLine {
        place: place.clone(),
        class,
        open: true,
        start: LineStart::Start,
    };
    let of = |place| [WorkClass::Interactive, WorkClass::Bulk].map(|class| line(place, class));
    let lines = [of(&Place::Any), of(&Place::Main)].concat();
    let look = LineQuery {
        page: 100,
        ..LineQuery::first_page(lines, Vec::new(), Vec::new())
    };
    let tasks = store.waiting(&look).await.unwrap().tasks;
    tasks.into_iter().find(|task| task.id == id).unwrap()
}

/// Another main takes the task `id`.
pub(super) async fn taken_elsewhere(store: &dyn Storage, id: &str) -> Claim {
    let holder = Holder::Main {
        name: OTHER_NODE.into(),
        process: PROCESS.into(),
    };
    let lease = TaskLease {
        token: id,
        holder: &holder,
        ttl: LONG,
    };
    let task = row(store, id).await;
    store.take(&task, &lease, true).await.unwrap().unwrap()
}

/// Another main that holds the task `id` crashes.
pub(super) async fn crash(store: &dyn Storage, id: &str) {
    taken_elsewhere(store, id).await;
    let dropped = Freed::dropped(Place::Any);
    let end = store.free(id, id, &dropped).await.unwrap();
    assert_eq!(end, FreeEnd::Freed);
}
