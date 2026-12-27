use std::collections::VecDeque;
use std::time::Duration;

use apollo_domain::place::Place;
use apollo_domain::task::WorkClass;
use apollo_storage::StorageError;
use apollo_storage::dto::{LineQuery, LineStart, LineView, QueriedLine, WaitingTask};
use apollo_storage::store::Storage;
use tokio::time::Instant;

use super::failures::{Failure, Failures};
use super::line::{CanRun, LineRuns};
use super::{Asker, Needs};
use crate::error::EngineError;
use crate::scheduler::model_counts::ModelHold;

/// A place an asker looks at for one class of work, and whether tasks within
/// their head start are shown to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Wanted {
    pub(super) place: Place,
    pub(super) class: WorkClass,
    pub(super) open: bool,
}

/// One search for the next task an asker can run, through groups of lines: all
/// of a group before the next one, and the oldest over the lines of a group.
/// It goes on behind the tasks it passes over, to the end of every line, so
/// nothing is hidden behind them.
pub(super) struct Walk<'a> {
    store: &'a dyn Storage,
    runs: &'a dyn LineRuns,
    asker: &'a mut Asker,
    failures: &'a mut Failures,
    /// How long one call of the database may take.
    limit: Duration,
    query: LineQuery,
    /// The lines of each group, by their index in `lines`.
    groups: Vec<Vec<usize>>,
    lines: Vec<WalkedLine>,
}

/// One line, as far as the walk has come in it.
struct WalkedLine {
    wanted: Wanted,
    /// The database's time, read before the look.
    now: i64,
    /// When the look began, if it started at the start of the line.
    from_start: Option<Instant>,
    /// Those read and not judged yet.
    tasks: VecDeque<WaitingTask>,
    /// Where the next page starts; `None`: the line has ended behind `tasks`.
    next: Option<LineStart>,
    /// The oldest task that isn't passed over for good: one that may run, or
    /// that can't only for now.
    stays: Option<i64>,
    /// The last task judged.
    judged: Option<i64>,
    /// An older task entered while the line was looked at again.
    entered: Option<i64>,
}

impl WalkedLine {
    fn key(&self) -> (Place, WorkClass) {
        (self.wanted.place.clone(), self.wanted.class)
    }

    /// Takes over what `view` has of this line.
    fn read(&mut self, view: &mut LineView) {
        let (place, class) = self.key();
        self.now = view.now;
        self.tasks = view
            .tasks
            .extract_if(.., |task| task.place == place && task.class == class)
            .collect();
        self.next = view.next.remove(&(place, class));
    }

    /// Every task of it was judged.
    fn ended(&self) -> bool {
        self.tasks.is_empty() && self.next.is_none()
    }

    /// Where the next look may start: not behind a task that stays, nor behind
    /// one nobody judged. `None` when the walk learned nothing of the line.
    fn bound(&self) -> Option<i64> {
        let at = self
            .stays
            .or(self.ended().then_some(self.now))
            .or(self.judged)?;
        Some(self.entered.map_or(at, |entered| at.min(entered)))
    }
}

impl<'a> Walk<'a> {
    /// Looks at the first page of every line of `groups`. `pins` are the mains
    /// whose files the asker can read. `None` when the look failed or the asker
    /// stops.
    pub(super) async fn begin(
        store: &'a dyn Storage, runs: &'a dyn LineRuns, asker: &'a mut Asker,
        failures: &'a mut Failures, limit: Duration, pins: &[String], groups: Vec<Vec<Wanted>>,
    ) -> Option<Self> {
        asker.bounds.begin_walk();
        asker.needs.begin_walk();
        let began = Instant::now();
        let mut indexes = 0..;
        let grouped = groups
            .iter()
            .map(|group| indexes.by_ref().take(group.len()).collect())
            .collect();
        let mut lines = Vec::new();
        let mut asked = Vec::new();
        for wanted in groups.into_iter().flatten() {
            let start = asker
                .bounds
                .start(&(wanted.place.clone(), wanted.class), began);
            asked.push(QueriedLine {
                place: wanted.place.clone(),
                class: wanted.class,
                open: wanted.open,
                start: start.clone(),
            });
            lines.push(WalkedLine {
                wanted,
                now: 0,
                from_start: (start == LineStart::Start).then_some(began),
                tasks: VecDeque::new(),
                next: Some(start),
                stays: None,
                judged: None,
                entered: None,
            });
        }
        let query = LineQuery::first_page(asked, pins.to_vec(), Vec::new());
        let mut walk = Self {
            store,
            runs,
            asker,
            failures,
            limit,
            query,
            groups: grouped,
            lines,
        };
        let mut view = walk.look(&walk.query.clone()).await?;
        for line in &mut walk.lines {
            line.read(&mut view);
        }
        walk.look_again(&view).await?;
        Some(walk)
    }

    /// Reads the lines again in front of whose bound a task entered, from that
    /// task on. At most once, so tasks that keep coming don't hold the walk up:
    /// a still older one is left to the next walk.
    async fn look_again(&mut self, view: &LineView) -> Option<()> {
        let mut again = Vec::new();
        for line in &self.lines {
            let key = line.key();
            if let Some(&at) = view.entered.get(&key) {
                self.asker.bounds.move_back(&key, at);
                let (place, class) = key;
                again.push(QueriedLine {
                    place,
                    class,
                    open: line.wanted.open,
                    start: LineStart::Bound(at),
                });
            }
        }
        if again.is_empty() {
            return Some(());
        }
        let query = LineQuery {
            lines: again,
            ..self.query.clone()
        };
        let mut view = self.look(&query).await?;
        for line in &mut self.lines {
            let key = line.key();
            if query
                .lines
                .iter()
                .any(|l| (&l.place, l.class) == (&key.0, key.1))
            {
                line.read(&mut view);
                line.entered = view.entered.get(&key).copied();
                if let Some(at) = line.entered {
                    self.asker.bounds.move_back(&key, at);
                }
            }
        }
        Some(())
    }

    /// The next task the asker can run, in order, counted for its models. `None`
    /// when there is none, when the walk has read all it may, when the database
    /// fails or when the asker stops.
    pub(super) async fn next(&mut self) -> Option<(WaitingTask, ModelHold)> {
        while let Some(group) = self.groups.first().cloned() {
            for &i in &group {
                self.fill(i).await?;
            }
            let oldest = group
                .into_iter()
                .filter_map(|i| {
                    let task = self.lines[i].tasks.front()?;
                    Some(((task.queued_at, &task.id), i))
                })
                .min();
            let Some((_, i)) = oldest else {
                self.groups.remove(0);
                continue;
            };
            let line = &mut self.lines[i];
            let task = line.tasks.front()?;
            let answer = {
                let needs: &mut Needs = &mut self.asker.needs;
                Self::within(self.runs, self.limit, self.runs.can_run(task, needs)).await?
            };
            let answer = match answer {
                Ok(CanRun::Unread) => return None,
                Ok(answer) => answer,
                Err(error) => {
                    self.failures.note(Failure::Read, &task.id, &error);
                    // A database that doesn't answer wouldn't for the next
                    // task either. Another error may be this task's alone.
                    let silent = matches!(error, EngineError::Storage(StorageError::Timeout(_)));
                    if silent || !self.asker.needs.may_read() {
                        return None;
                    }
                    CanRun::NotNow
                }
            };
            let task = line.tasks.pop_front()?;
            line.judged = Some(task.queued_at);
            match answer {
                CanRun::NotUntilChange => {}
                CanRun::NotNow | CanRun::Unread => {
                    line.stays.get_or_insert(task.queued_at);
                }
                CanRun::Yes(hold) => {
                    line.stays.get_or_insert(task.queued_at);
                    return Some((task, hold));
                }
            }
        }
        None
    }

    /// Whether it ended before it came to `task` in that task's line.
    pub(super) fn missed(&self, task: &WaitingTask) -> bool {
        self.lines.iter().any(|line| {
            (&line.wanted.place, line.wanted.class) == (&task.place, task.class)
                && !line.ended()
                && line.judged.is_none_or(|at| at < task.queued_at)
        })
    }

    /// Reads pages of the line `i` until it has a task to judge or ends.
    async fn fill(&mut self, i: usize) -> Option<()> {
        while self.lines[i].tasks.is_empty()
            && let Some(start) = self.lines[i].next.clone()
        {
            let wanted = self.lines[i].wanted.clone();
            let page = self.query.next_page(QueriedLine {
                place: wanted.place,
                class: wanted.class,
                open: wanted.open,
                start,
            });
            let mut view = self.look(&page).await?;
            let line = &mut self.lines[i];
            // The time of the first page stays: the line is known as of then.
            let now = line.now;
            line.read(&mut view);
            line.now = now;
        }
        Some(())
    }

    /// Doesn't look at the lines of `class` any more.
    pub(super) fn leave(&mut self, class: WorkClass) {
        let lines = &self.lines;
        for group in &mut self.groups {
            group.retain(|&i| lines[i].wanted.class != class);
        }
    }

    pub(super) fn failed(&mut self, failure: Failure, task: &str, error: &StorageError) {
        self.failures.note(failure, task, error);
    }

    /// Notes for the asker where its next look at each line starts.
    pub(super) fn finish(self) {
        for line in &self.lines {
            if let Some(at) = line.bound() {
                self.asker.bounds.set(&line.key(), at, line.from_start);
            }
        }
    }

    async fn look(&mut self, query: &LineQuery) -> Option<LineView> {
        let read = Self::within(self.runs, self.limit, self.store.waiting(query)).await?;
        read.inspect_err(|error| self.failures.note(Failure::Look, "", error))
            .ok()
    }

    /// What `read` gives within `limit`; `None` once the asker stops, which
    /// drops it. Only for calls that change nothing.
    pub(super) async fn within<T, E: From<StorageError>>(
        runs: &dyn LineRuns, limit: Duration, read: impl Future<Output = Result<T, E>>,
    ) -> Option<Result<T, E>> {
        tokio::select! {
            biased;
            () = runs.stopped() => None,
            read = tokio::time::timeout(limit, read) => {
                Some(read.unwrap_or_else(|_| Err(StorageError::Timeout(limit).into())))
            }
        }
    }
}
