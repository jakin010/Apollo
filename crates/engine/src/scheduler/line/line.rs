use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::place::{Place, ServerName};
use apollo_domain::task::WorkClass;
use apollo_storage::dto::{Claim, FreeEnd, Freed, WaitingTask};
use apollo_storage::store::Storage;
use apollo_storage::{Holder, StorageError, TaskLease};
use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;

use super::failures::{Failure, Failures};
use super::walk::{Walk, Wanted};
use super::{Asker, LineWaker, Needs};
use crate::error::EngineError;
use crate::scheduler::model_counts::ModelHold;
use crate::scheduler::run_slots::{AloneWait, ReservedSlot, RunSlot, RunSlots};

/// How often a line is looked at when nothing wakes it: work another main put
/// into it or freed.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// How often a line that stops tries to give back what it holds, a
/// [`LOOK_EVERY`] apart.
const LAST_TRIES: u32 = 5;

/// What a [`Line`] asks the one it takes work for.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub(crate) trait LineRuns: Send + Sync {
    /// Whether `task` can run here now. `needs` remembers what a read of a
    /// task's results said, and how many more this walk may read. An error is
    /// the database's failing.
    async fn can_run(&self, task: &WaitingTask, needs: &mut Needs) -> Result<CanRun, EngineError>;

    /// Whether any work may be taken now: not while memory is over its limit,
    /// nor while it drains or stops.
    fn takes_work(&self) -> bool;

    /// Ends once no work will be taken any more, at once if so.
    async fn stopped(&self);

    /// The helper places and servers that waiting tasks prefer, whoever is
    /// configured here.
    fn preferred(&self) -> Vec<PreferredPlace>;

    /// Starts the run of a task just taken.
    fn run(&self, taken: Taken);
}

/// Whether a waiting task can run here.
pub(crate) enum CanRun {
    /// It can, and counts for its models as long as the hold lives.
    Yes(ModelHold),
    /// Not before something changes here: a model or judge it needs is missing.
    NotUntilChange,
    /// Not now, but once a run here ends: a model it needs is full.
    NotNow,
    /// Only its stored results tell, and this walk has read all it may.
    Unread,
}

/// A place that waiting tasks prefer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreferredPlace {
    pub(crate) name: ServerName,
    /// Whether a main may take a task of it within its head start: no helper
    /// there has room.
    pub(crate) open: bool,
}

/// A task taken from the line, and what its run holds.
pub(crate) struct Taken {
    /// As the look showed it.
    pub(crate) task: WaitingTask,
    pub(crate) token: String,
    pub(crate) claim: Claim,
    /// When the take was sent: the claim lasts at least its length from then.
    pub(crate) sent: Instant,
    pub(crate) slot: RunSlot,
    /// Its place among the tasks held with its models.
    pub(crate) models: ModelHold,
}

/// Takes work from the line in the database for each free slot of a main: its
/// own places first, then what anyone may run, the class by the rule of
/// [`RunSlots`], and the oldest. It passes over what the main can't run now.
///
/// A task with a counted crash runs alone. When it is next and the main holds
/// other work, nothing more is taken until that work is done or the task no
/// longer waits.
pub(crate) struct Line {
    store: Arc<dyn Storage>,
    runs: Arc<dyn LineRuns>,
    slots: RunSlots,
    /// The main's own name, and the claims it writes.
    name: String,
    holder: Holder,
    /// How long a claim lasts. No call of the database is waited for longer.
    ttl: Duration,
    asker: Asker,
    failures: Failures,
    /// Woken when this main put a task into the line.
    put: Arc<Notify>,
    /// The task with a counted crash that waits for this main to be empty.
    alone: Option<(AloneWait, WaitingTask)>,
    /// The claims to give back.
    unwanted: Vec<Unwanted>,
}

/// A claim no run holds, to be given back.
struct Unwanted {
    id: String,
    token: String,
    place: Place,
    /// When the database last left a call about it without an answer, if its
    /// take was one: that take may land late.
    unanswered: Option<Instant>,
}

impl Line {
    /// The line of the main `name`, whose `process` is new at each of its
    /// starts.
    pub(crate) fn new(
        store: Arc<dyn Storage>, runs: Arc<dyn LineRuns>, slots: RunSlots, name: &str,
        process: &str, ttl: Duration,
    ) -> Self {
        Self {
            store,
            runs,
            slots,
            name: name.to_string(),
            holder: Holder::Main {
                name: name.to_string(),
                process: process.to_string(),
            },
            ttl,
            asker: Asker::default(),
            failures: Failures::default(),
            put: Arc::default(),
            alone: None,
            unwanted: Vec::new(),
        }
    }

    /// How many tasks it remembers the needs of.
    #[cfg(test)]
    pub(crate) fn remembered(&self) -> usize {
        self.asker.needs.len()
    }

    /// Tells it from outside that there may be more to take.
    pub(crate) fn waker(&self) -> LineWaker {
        LineWaker::new(Arc::clone(&self.put), self.asker.bounds.drops())
    }

    /// Takes work until [`LineRuns::stopped`]. End it that way and wait for it:
    /// dropped in between, it could leave a claim behind that nobody gives back.
    pub(crate) async fn run(mut self) {
        let mut tick = tokio::time::interval(LOOK_EVERY);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = self.runs.stopped() => break,
                () = self.slots.freed() => {}
                () = self.put.notified() => {}
                _ = tick.tick() => {}
            }
            self.wake_up().await;
        }
        self.give_back_at_stop().await;
    }

    /// Takes work for each free slot, until there is none for the next one.
    pub(crate) async fn wake_up(&mut self) {
        while self.runs.takes_work()
            && let Some((slot, waited)) = self.next_slot().await
        {
            let took = self.fill(slot, waited).await;
            self.check_needs().await;
            if !took {
                break;
            }
        }
        if !self.runs.takes_work() {
            // The task that waited to run alone isn't taken now, so it mustn't
            // keep the slots from what was taken at submit.
            self.alone = None;
        }
        // Also while no slot is free, for the tasks that others take.
        self.check_needs().await;
        self.give_back().await;
        self.asker.bounds.end_wake_up();
        self.failures.end_wake_up();
    }

    /// A free slot to look for work for. While a task waits to run alone, only
    /// once this main is empty, or once the task no longer waits or can't run
    /// here any more. With it the task that waited, whose turn it is.
    async fn next_slot(&mut self) -> Option<(ReservedSlot, Option<WaitingTask>)> {
        let any = |slot| (slot, None);
        let Some((wait, task)) = self.alone.take() else {
            return self.slots.reserve().map(any);
        };
        let wait = match wait.reserve() {
            Ok(slot) => return Some((slot, Some(task))),
            Err(wait) => wait,
        };
        let asked = [(task.id.clone(), task.changes)];
        let check = self.store.still_waiting(&asked);
        let answer = Walk::within(self.runs.as_ref(), self.ttl, check).await;
        let goes_on = match answer {
            Some(Ok(waiting)) => !waiting.is_empty() && self.still_runs(&task).await,
            Some(Err(error)) => {
                self.failures.note(Failure::Check, &task.id, &error);
                true
            }
            None => true,
        };
        if !goes_on {
            drop(wait);
            return self.slots.reserve().map(any);
        }
        self.alone = Some((wait, task));
        None
    }

    /// Whether the task that waits to run alone can run here once the others are
    /// done. A full model doesn't matter: they are what fills it.
    async fn still_runs(&mut self, task: &WaitingTask) -> bool {
        let needs = &mut self.asker.needs;
        needs.begin_walk();
        let answer = self.runs.can_run(task, needs);
        match Walk::within(self.runs.as_ref(), self.ttl, answer).await {
            Some(Ok(answer)) => !matches!(answer, CanRun::NotUntilChange),
            Some(Err(error)) => {
                self.failures.note(Failure::Read, &task.id, &error);
                true
            }
            None => true,
        }
    }

    /// Looks for a task for `slot` and starts it. Whether it did; if not, there
    /// is nothing to take before the next wake-up. `waited` is the task that
    /// waited to run alone. When a failure keeps it from its turn, it waits on.
    async fn fill(&mut self, mut slot: ReservedSlot, waited: Option<WaitingTask>) -> bool {
        let first = waited.as_ref().map(|task| (task.place.clone(), task.class));
        let groups = self.wanted(&slot.classes(), first);
        let Self {
            store,
            runs,
            asker,
            failures,
            ..
        } = self;
        let pins = [self.name.clone()];
        let walk = Walk::begin(
            store.as_ref(),
            runs.as_ref(),
            asker,
            failures,
            self.ttl,
            &pins,
            groups,
        );
        let Some(mut walk) = walk.await else {
            self.leave(slot, waited);
            return false;
        };
        let found = loop {
            let Some((task, models)) = walk.next().await else {
                let missed = waited.filter(|task| walk.missed(task));
                break Err((slot, missed));
            };
            let run_slot = if task.attempts > 0 {
                match slot.into_slot_alone(task.class) {
                    Ok(run_slot) => run_slot,
                    Err(wait) => {
                        tracing::info!(task = %task.id, attempts = task.attempts, "a task that crashed runs alone: taking nothing until the other runs are done");
                        self.alone = Some((wait, task));
                        walk.finish();
                        return false;
                    }
                }
            } else {
                match slot.into_slot(task.class) {
                    Ok(run_slot) => run_slot,
                    Err(unchanged) => {
                        slot = unchanged;
                        walk.leave(task.class);
                        continue;
                    }
                }
            };
            // The run may have to stop before its take is sent.
            if !runs.takes_work() {
                break Err((run_slot.into_reserved(), None));
            }
            let token = uuid::Uuid::new_v4().to_string();
            let sent = Instant::now();
            let lease = TaskLease {
                token: &token,
                holder: &self.holder,
                ttl: self.ttl,
            };
            // Never dropped once sent: it may land.
            let take = tokio::time::timeout(self.ttl, store.take(&task, &lease, true))
                .await
                .unwrap_or(Err(StorageError::Timeout(self.ttl)));
            match take {
                Ok(Some(claim)) => {
                    break Ok(Taken {
                        task,
                        token,
                        claim,
                        sent,
                        slot: run_slot,
                        models,
                    });
                }
                // Another was first, or it changed since the look.
                Ok(None) => slot = run_slot.into_reserved(),
                Err(error) => {
                    walk.failed(Failure::Take, &task.id, &error);
                    self.unwanted.push(Unwanted {
                        id: task.id.clone(),
                        token,
                        place: task.place.clone(),
                        unanswered: Some(Instant::now()),
                    });
                    let alone = if task.attempts > 0 {
                        Some(task)
                    } else {
                        waited.filter(|task| walk.missed(task))
                    };
                    break Err((run_slot.into_reserved(), alone));
                }
            }
        };
        walk.finish();
        let taken = match found {
            Ok(taken) => taken,
            Err((slot, alone)) => {
                self.leave(slot, alone);
                return false;
            }
        };
        self.asker.needs.forget(&taken.task.id);
        if !self.runs.takes_work() {
            tracing::info!(task = %taken.task.id, "took a task as this instance stopped taking work; giving it back");
            self.unwanted.push(Unwanted {
                id: taken.task.id,
                token: taken.token,
                place: taken.task.place,
                unanswered: None,
            });
            taken.slot.into_reserved().put_back();
            return false;
        }
        tracing::info!(task = %taken.task.id, attempts = taken.claim.attempts, "took a task from the line");
        self.runs.run(taken);
        true
    }

    /// Gives back a slot nothing was taken for. While `alone` waits to run
    /// alone, nobody else gets one.
    fn leave(&mut self, slot: ReservedSlot, alone: Option<WaitingTask>) {
        match alone {
            Some(task) => self.alone = Some((slot.into_wait(), task)),
            None => slot.put_back(),
        }
    }

    /// The places to look at for work of `classes`, in order: the main's own,
    /// then those of anyone, and within that the classes. Only when the slot
    /// is bulk work's turn does its class go before the place. The line `first`
    /// goes before all of them, else younger work of another one could get in front of the task
    /// that waited to run alone, each time this main is empty.
    fn wanted(&self, classes: &[WorkClass], first: Option<(Place, WorkClass)>) -> Vec<Vec<Wanted>> {
        // An old node id may not be a server's name; then no task names it.
        let own = self.name.parse().ok().map(Place::Only);
        let own: Vec<_> = [Place::Main].into_iter().chain(own).collect();
        let own = own.into_iter().map(|place| (place, true)).collect();
        let preferred = self.runs.preferred();
        let anyones: Vec<_> = [(Place::Any, true)]
            .into_iter()
            .chain(
                preferred
                    .into_iter()
                    .map(|p| (Place::Prefer(p.name), p.open)),
            )
            .collect();
        let ranks: [Vec<(Place, bool)>; 2] = [own, anyones];
        let group = |rank: &Vec<(Place, bool)>, class: WorkClass| -> Vec<Wanted> {
            rank.iter()
                .map(|(place, open)| Wanted {
                    place: place.clone(),
                    class,
                    open: *open,
                })
                .collect()
        };
        let mut groups = Vec::new();
        if classes.first() == Some(&WorkClass::Bulk) {
            for &class in classes {
                groups.extend(ranks.iter().map(|rank| group(rank, class)));
            }
        } else {
            for rank in &ranks {
                groups.extend(classes.iter().map(|&class| group(rank, class)));
            }
        }
        if let Some((place, class)) = first {
            let is_first = |line: &mut Wanted| line.place == place && line.class == class;
            let first = groups
                .iter_mut()
                .flat_map(|group| group.extract_if(.., is_first));
            let first = first.collect();
            groups.insert(0, first);
        }
        groups
    }

    /// Forgets what is remembered of tasks that no longer wait, if a check is
    /// due.
    async fn check_needs(&mut self) {
        let asked = self.asker.needs.to_check();
        if asked.is_empty() {
            return;
        }
        let check = self.store.still_waiting(&asked);
        match Walk::within(self.runs.as_ref(), self.ttl, check).await {
            Some(Ok(waiting)) => self.asker.needs.check(&asked, waiting),
            Some(Err(error)) => self.failures.note(Failure::Check, "", &error),
            None => {}
        }
    }

    /// The last [`Line::give_back`], tried a few times: a take may still land,
    /// and after this nobody gives its claim back.
    async fn give_back_at_stop(&mut self) {
        let began = Instant::now();
        self.give_back().await;
        for _ in 1..LAST_TRIES {
            if self.unwanted.is_empty() || began.elapsed() >= self.ttl {
                return;
            }
            tokio::time::sleep(LOOK_EVERY).await;
            self.give_back().await;
        }
    }

    /// Gives back the claims no run holds. What fails is tried again at the
    /// next wake-up.
    async fn give_back(&mut self) {
        let mut left = Vec::new();
        let mut silent = false;
        for mut claim in std::mem::take(&mut self.unwanted) {
            if silent {
                // Its take gets no answer for as long either.
                claim.unanswered = claim.unanswered.map(|_| Instant::now());
                left.push(claim);
                continue;
            }
            let freed = Freed::given_back(claim.place.clone());
            let free = self.store.free(&claim.id, &claim.token, &freed);
            let end = tokio::time::timeout(self.ttl, free)
                .await
                .unwrap_or(Err(StorageError::Timeout(self.ttl)));
            match end {
                Ok(FreeEnd::Freed) => {}
                // Its take may still be on its way.
                Ok(_)
                    if claim
                        .unanswered
                        .is_some_and(|since| since.elapsed() < self.ttl) =>
                {
                    left.push(claim);
                }
                Ok(_) => {}
                Err(error) => {
                    self.failures.note(Failure::GiveBack, &claim.id, &error);
                    silent = true;
                    claim.unanswered = claim.unanswered.map(|_| Instant::now());
                    left.push(claim);
                }
            }
        }
        self.unwanted = left;
    }
}
