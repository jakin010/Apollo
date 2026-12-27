use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use apollo_domain::place::Place;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::WorkClass;
use apollo_storage::StorageError;
use apollo_storage::dto::WaitingCount;
use apollo_storage::store::Storage;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::error::EngineError;
use crate::live::Live;

/// The limits for accepting work, checked against the line all mains share:
/// what the database counted last, and what this main accepted since. So
/// several mains together pass a limit by what they accept within a second at
/// most.
pub(crate) struct LineCounts {
    store: Arc<dyn Storage>,
    /// The snapshot in force: a reload changes the limits at once.
    live: Arc<RwLock<Arc<Live>>>,
    node: String,
    /// Held while the database counts, so that it counts once at a time.
    turn: tokio::sync::Mutex<()>,
    state: Arc<Mutex<State>>,
}

/// Work that asks for a place.
#[derive(Debug, Clone)]
pub(crate) enum NewWork {
    Classify {
        class: WorkClass,
        /// This main has a free slot for it and knows of no older work that
        /// waits for that slot. Then it doesn't wait, so no limit is asked.
        at_once: bool,
    },
    Judge(JudgeName),
}

/// What waits and is unfinished in the whole database, with what this main
/// accepted since the database counted.
#[derive(Debug, Clone)]
pub(crate) struct LineNumbers {
    /// Waiting Classify tasks that a main may run.
    pub(crate) interactive: usize,
    pub(crate) bulk: usize,
    /// Every configured judge.
    pub(crate) judges: BTreeMap<JudgeName, JudgeNumbers>,
    /// Every line that holds a task, helpers' ones too, as the database
    /// counted it.
    pub(crate) lines: Vec<WaitingCount>,
    /// How long ago the database was asked. Nothing else asks: old numbers
    /// stand until the database counts again.
    #[cfg(test)]
    pub(crate) age: Duration,
}

impl LineNumbers {
    /// What waits for a bulk slot: bulk work and the judges' tasks.
    pub(crate) fn waiting_for_bulk(&self) -> usize {
        let judges = self.judges.values().map(|judge| judge.waiting);
        self.bulk + judges.sum::<usize>()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct JudgeNumbers {
    /// Waiting and running ones.
    pub(crate) unfinished: usize,
    pub(crate) waiting: usize,
}

/// A place for one task that isn't stored yet. Dropped before
/// [`Accepted::stored`] it gives the place back.
#[must_use]
pub(crate) struct Accepted {
    state: Arc<Mutex<State>>,
    /// Its addition; `None` once it is stored, and for a task taken at once.
    addition: Option<u64>,
    class: Option<WorkClass>,
}

#[derive(Default)]
struct State {
    answer: Option<Answer>,
    additions: BTreeMap<u64, Addition>,
    /// Goes up with each addition, store and question, and so tells which came
    /// first.
    moment: u64,
    /// The last count failed, which was logged.
    failing: bool,
}

/// What the database counted last.
struct Answer {
    asked_at: Instant,
    lines: Counted<Vec<WaitingCount>>,
    judges: BTreeMap<JudgeName, Counted<JudgeNumbers>>,
}

/// One question's answer.
struct Counted<T> {
    /// When it was sent, as a [`State::moment`].
    sent: u64,
    /// Above it a number says only that there are more.
    limit: usize,
    found: T,
}

/// A task this main accepted.
struct Addition {
    counts: Counts,
    /// When the store had answered, as a [`State::moment`].
    stored: Option<u64>,
}

/// What an [`Addition`] counts toward.
enum Counts {
    Waiting(WorkClass),
    Judge { name: JudgeName, waits: bool },
}

impl LineCounts {
    /// How often the database counts.
    pub(crate) const EVERY: Duration = Duration::from_secs(1);

    /// How old numbers may be that tell whether older work waits, when nothing
    /// counts every second.
    const FRESH: Duration = Duration::from_secs(5);

    /// How far a line without a limit is counted.
    pub(super) const WITHOUT_LIMIT: usize = 10_000;

    /// Counts in `store` for the main `node`, under the limits of the snapshot
    /// in `live`. Nothing is counted before [`LineCounts::spawn`] or
    /// [`LineCounts::refresh`], or the first [`LineCounts::accept`].
    pub(crate) fn new(
        store: Arc<dyn Storage>, live: Arc<RwLock<Arc<Live>>>, node: impl Into<String>,
    ) -> Self {
        Self {
            store,
            live,
            node: node.into(),
            turn: tokio::sync::Mutex::default(),
            state: Arc::default(),
        }
    }

    /// Counts now and then every second, until the returned task is aborted. A
    /// slow answer makes the next question later.
    pub(crate) fn spawn(self: &Arc<Self>) -> JoinHandle<()> {
        let counts = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Self::EVERY);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                // Logged there; the next one tries again.
                let _ = counts.refresh().await;
            }
        })
    }

    /// Lets the database count, after a count that is going on. A failure
    /// keeps the last numbers.
    pub(crate) async fn refresh(&self) -> Result<(), StorageError> {
        let _turn = self.turn.lock().await;
        self.count().await
    }

    /// A place for `work`, refused when its limit is reached. Waits for the
    /// database, `[database].timeout` at most, only when it hasn't counted
    /// yet, or not as far as a limit that was raised since.
    pub(crate) async fn accept(&self, work: NewWork) -> Result<Accepted, EngineError> {
        let accepted = |addition, class| Accepted {
            state: Arc::clone(&self.state),
            addition,
            class,
        };
        let class = match &work {
            NewWork::Classify { class, .. } => Some(*class),
            NewWork::Judge(_) => None,
        };
        if let NewWork::Classify { at_once: true, .. } = work {
            return Ok(accepted(None, class));
        }
        self.counted_for(&work).await?;
        let live = self.live();
        // Held across the check and the addition, so that two requests can't
        // both take the last place.
        let mut state = self.state();
        let counts = match work {
            NewWork::Classify { class, .. } => {
                let limit = Self::class_limit(&live, class);
                let waiting = state.waiting(class, &self.node);
                if limit > 0 && waiting >= limit {
                    return Err(match class {
                        WorkClass::Interactive => EngineError::queue_full(waiting, limit),
                        WorkClass::Bulk => EngineError::bulk_queue_full(waiting, limit),
                    });
                }
                Counts::Waiting(class)
            }
            NewWork::Judge(name) => {
                let limit = Self::judge_limit(&live, &name)?;
                let unfinished = state.judge(&name).unfinished;
                if unfinished >= limit {
                    return Err(EngineError::judge_full(&name, unfinished, limit));
                }
                Counts::Judge { name, waits: false }
            }
        };
        let addition = state.add(counts, None);
        Ok(accepted(Some(addition), class))
    }

    /// The numbers now; `None` before the database counted for the first time.
    pub(crate) fn numbers(&self) -> Option<LineNumbers> {
        let state = self.state();
        let answer = state.answer.as_ref()?;
        Some(LineNumbers {
            interactive: state.waiting(WorkClass::Interactive, &self.node),
            bulk: state.waiting(WorkClass::Bulk, &self.node),
            judges: answer
                .judges
                .keys()
                .map(|name| (name.clone(), state.judge(name)))
                .collect(),
            lines: answer.lines.found.clone(),
            #[cfg(test)]
            age: answer.asked_at.elapsed(),
        })
    }

    /// Returns once the database counted within the last few seconds. When it
    /// fails, the last numbers have to do; without any it is the error.
    pub(crate) async fn keep_fresh(&self) -> Result<(), EngineError> {
        let fresh = |state: &State| {
            let answer = state.answer.as_ref();
            answer.is_some_and(|answer| answer.asked_at.elapsed() < Self::FRESH)
        };
        if fresh(&self.state()) {
            return Ok(());
        }
        let _turn = self.turn.lock().await;
        // Another request may have waited for the same count.
        if fresh(&self.state()) {
            return Ok(());
        }
        match self.count().await {
            Err(error) if self.state().answer.is_none() => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Whether work waits that this main takes before a new task of `class` at
    /// `place`, for a slot that goes to `classes` in that order. It follows the
    /// order of the main's line: its own places before those of anyone, and the
    /// class before the place only when the slot is bulk work's turn.
    pub(crate) fn older_waits(
        &self, place: &Place, class: WorkClass, classes: &[WorkClass],
    ) -> bool {
        let bulk_first = classes.first() == Some(&WorkClass::Bulk);
        let turn = |place: &Place, class: WorkClass| {
            let rank = match place {
                Place::Main => 0,
                Place::Only(name) if name.as_str() == self.node => 0,
                Place::Any | Place::Prefer(_) => 1,
                Place::Only(_) => return None,
            };
            let class = classes.iter().position(|of| *of == class)?;
            Some(if bulk_first {
                (class, rank)
            } else {
                (rank, class)
            })
        };
        let Some(own) = turn(place, class) else {
            return true;
        };
        let state = self.state();
        let counted = state.answer.iter().flat_map(|answer| &answer.lines.found);
        let counted = counted
            .filter(|line| line.tasks > 0)
            .filter_map(|line| turn(&line.place, line.class));
        let added = state.additions.values().filter_map(|a| match &a.counts {
            Counts::Waiting(class) => turn(&Place::Any, *class),
            Counts::Judge { waits: true, .. } => turn(&Place::Main, WorkClass::Bulk),
            Counts::Judge { waits: false, .. } => None,
        });
        counted.chain(added).any(|waiting| waiting <= own)
    }

    /// Returns once the numbers can decide on `work`. When the database fails,
    /// the last ones have to do; without any it is the error.
    async fn counted_for(&self, work: &NewWork) -> Result<(), EngineError> {
        if self.can_decide(work)? {
            return Ok(());
        }
        let counted = self
            .within_timeout(async {
                let _turn = self.turn.lock().await;
                // Another request may have waited for the same count.
                if matches!(self.can_decide(work), Ok(true)) {
                    return Ok(());
                }
                self.count().await
            })
            .await;
        match counted {
            Err(error) if self.state().answer.is_none() => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn can_decide(&self, work: &NewWork) -> Result<bool, EngineError> {
        let live = self.live();
        let state = self.state();
        let Some(answer) = &state.answer else {
            return Ok(false);
        };
        Ok(match work {
            NewWork::Classify { class, .. } => {
                let limit = Self::class_limit(&live, *class);
                limit <= answer.lines.limit || state.waiting(*class, &self.node) >= limit
            }
            NewWork::Judge(name) => {
                let limit = Self::judge_limit(&live, name)?;
                let counted = answer.judges.get(name).map(|judge| judge.limit);
                counted.is_some_and(|counted| limit <= counted)
                    || state.judge(name).unfinished >= limit
            }
        })
    }

    /// Asks the database for every number. The caller holds the turn.
    async fn count(&self) -> Result<(), StorageError> {
        let counted = self.within_timeout(self.ask()).await;
        let mut state = self.state();
        match counted {
            Ok(answer) => {
                state.failing = false;
                state.keep(answer);
                Ok(())
            }
            Err(error) => {
                if !std::mem::replace(&mut state.failing, true) {
                    tracing::warn!(%error, "could not count the waiting tasks");
                }
                Err(error)
            }
        }
    }

    async fn ask(&self) -> Result<Answer, StorageError> {
        let live = self.live();
        let asked_at = Instant::now();
        let limit = [WorkClass::Interactive, WorkClass::Bulk]
            .map(|class| match Self::class_limit(&live, class) {
                0 => Self::WITHOUT_LIMIT,
                limit => limit,
            })
            .into_iter()
            .max()
            .unwrap_or(Self::WITHOUT_LIMIT);
        let sent = self.state().next_moment();
        let lines = Counted {
            sent,
            limit,
            found: self.store.waiting_counts(Self::stored_limit(limit)).await?,
        };
        let mut judges = BTreeMap::new();
        for (name, judge) in live.judges.all() {
            let limit = judge.max_queued;
            let sent = self.state().next_moment();
            let numbers = JudgeNumbers {
                unfinished: self.store.unfinished_of(&name, limit).await? as usize,
                waiting: self.store.waiting_of_judge(&name, limit).await? as usize,
            };
            let counted = Counted {
                sent,
                limit: limit as usize,
                found: numbers,
            };
            judges.insert(name, counted);
        }
        Ok(Answer {
            asked_at,
            lines,
            judges,
        })
    }

    /// `work`, failing once `[database].timeout` passes (`0`: no limit).
    async fn within_timeout<T>(
        &self, work: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<T, StorageError> {
        match self.live().config.database.timeout {
            0 => work.await,
            secs => {
                let limit = Duration::from_secs(secs.into());
                tokio::time::timeout(limit, work)
                    .await
                    .unwrap_or(Err(StorageError::Timeout(limit)))
            }
        }
    }

    /// `[app].max_pending` or `max_pending_bulk`; 0 for no limit.
    fn class_limit(live: &Live, class: WorkClass) -> usize {
        match class {
            WorkClass::Interactive => live.max_pending,
            WorkClass::Bulk => live.max_pending_bulk,
        }
    }

    fn judge_limit(live: &Live, name: &JudgeName) -> Result<usize, EngineError> {
        let judge = live.judges.get(name);
        judge
            .map(|judge| judge.max_queued as usize)
            .ok_or_else(|| EngineError::UnknownJudge(name.clone()))
    }

    fn stored_limit(limit: usize) -> u32 {
        u32::try_from(limit).unwrap_or(u32::MAX)
    }

    fn live(&self) -> Arc<Live> {
        Arc::clone(&self.live.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        State::lock(&self.state)
    }
}

impl Accepted {
    /// The store has answered: the task is stored, and `waits` when it is
    /// without a claim. What it adds counts until the database counted it.
    pub(crate) fn stored(mut self, waits: bool) {
        let addition = self.addition.take();
        let mut state = State::lock(&self.state);
        let stored = state.next_moment();
        match (addition, self.class) {
            (Some(id), Some(_)) if !waits => {
                state.additions.remove(&id);
            }
            (Some(id), _) => {
                if let Some(addition) = state.additions.get_mut(&id) {
                    addition.stored = Some(stored);
                    if let Counts::Judge { waits: waiting, .. } = &mut addition.counts {
                        *waiting = waits;
                    }
                }
            }
            // It was to be taken at once, and waits after all.
            (None, Some(class)) if waits => {
                state.add(Counts::Waiting(class), Some(stored));
            }
            (None, _) => {}
        }
    }
}

impl Drop for Accepted {
    fn drop(&mut self) {
        if let Some(id) = self.addition {
            State::lock(&self.state).additions.remove(&id);
        }
    }
}

impl State {
    fn lock(state: &Mutex<Self>) -> MutexGuard<'_, Self> {
        state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_moment(&mut self) -> u64 {
        self.moment += 1;
        self.moment
    }

    fn add(&mut self, counts: Counts, stored: Option<u64>) -> u64 {
        let id = self.next_moment();
        self.additions.insert(id, Addition { counts, stored });
        id
    }

    /// Keeps `answer`, without the additions it must hold: those whose store
    /// had answered when their question was sent. One stored while the
    /// question was on its way may be in the answer too; it then counts twice
    /// until the next one, rather than not at all.
    fn keep(&mut self, answer: Answer) {
        self.additions.retain(|_, addition| {
            let sent = match &addition.counts {
                Counts::Waiting(_) => Some(answer.lines.sent),
                Counts::Judge { name, .. } => answer.judges.get(name).map(|judge| judge.sent),
            };
            match (addition.stored, sent) {
                (Some(stored), Some(sent)) => stored > sent,
                // The judge is gone from the config, and so is its limit.
                (Some(_), None) => false,
                (None, _) => true,
            }
        });
        self.answer = Some(answer);
    }

    /// The Classify tasks of `class` that wait where the main `node` may run
    /// them.
    fn waiting(&self, class: WorkClass, node: &str) -> usize {
        let runs_here = |place: &Place| match place {
            Place::Any | Place::Main | Place::Prefer(_) => true,
            Place::Only(name) => name.as_str() == node,
        };
        let counted: usize = self
            .answer
            .iter()
            .flat_map(|answer| &answer.lines.found)
            .filter(|line| line.class == class && runs_here(&line.place))
            .map(|line| line.tasks.saturating_sub(line.judge_tasks) as usize)
            .sum();
        let added = self
            .additions
            .values()
            .filter(|addition| matches!(addition.counts, Counts::Waiting(of) if of == class))
            .count();
        counted + added
    }

    fn judge(&self, name: &JudgeName) -> JudgeNumbers {
        let counted = self
            .answer
            .as_ref()
            .and_then(|answer| answer.judges.get(name))
            .map(|judge| judge.found)
            .unwrap_or_default();
        self.additions
            .values()
            .fold(counted, |numbers, addition| match &addition.counts {
                Counts::Judge { name: of, waits } if of == name => JudgeNumbers {
                    unfinished: numbers.unfinished + 1,
                    waiting: numbers.waiting + usize::from(*waits),
                },
                _ => numbers,
            })
    }
}
