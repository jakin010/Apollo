use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::place::Place;
use apollo_domain::task::Task;
use apollo_domain::{TaskError, TaskState};
use apollo_storage::dto::{
    EndReason, FoundCursor, FreeEnd, Freed, HeldClaim, Node, NodeKind, OverdueTask, SeenNode,
    WaitingKind, WaitingTask,
};
use apollo_storage::store::Storage;
use apollo_storage::{Holder, StorageError, TaskLease};
use async_trait::async_trait;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::known::Known;
use crate::error::EngineError;
use crate::ext::TaskSpecExt;
use crate::runner::{Missing, RunEnd};
use crate::scheduler::{Contact, Scheduler};

/// How long after the end of a pass the next one starts.
const EVERY: Duration = Duration::from_secs(10);

/// The most tasks of one kind a pass looks at.
const PAGE: usize = 64;

/// How long a helper's claim lasts.
const HELPER_LEASE: Duration = Duration::from_secs(120);

/// How long after the last look for work nobody knows the next one starts. With
/// [`Node::GONE_AFTER`] and one pass, a task whose model went away fails within
/// 6 minutes.
const UNKNOWN_EVERY: Duration = Duration::from_secs(50);

/// What the clean-up needs of the part that runs tasks.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub(crate) trait CleanUpRuns: Send + Sync {
    /// The claims this process holds, those it still has to give back too.
    fn held_tokens(&self) -> HashSet<String>;

    /// What this main can run now.
    fn known(&self) -> Known;

    /// The models that the revision of `kind` runs.
    async fn models(&self, kind: &WaitingKind) -> Result<Vec<String>, EngineError>;

    /// The models that `task` still has to run, over all its stages.
    async fn unfinished_models(&self, task: &WaitingTask) -> Result<Vec<String>, EngineError>;

    /// Ends `task`, which `token` holds, outside its run: the finish, its
    /// FINISHED event and the counts of a run's end. It waited or ran at
    /// `place`, and ends for `cause`. The state written; `None` when somebody
    /// else ended it first or holds it now.
    async fn end(
        &self, task: &Task, token: &str, end: RunEnd, place: &Place, cause: EndCause,
    ) -> Result<Option<TaskState>, EngineError>;
}

/// Why a task ended outside its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndCause {
    Cancelled,
    /// It waited until its end time.
    WaitedOut,
    /// It was still held 30 s after its end time.
    CutOff,
    /// Its holders crashed too often.
    Crashes,
    /// The main its input is local to is gone.
    MainGone,
    /// No main knows its model or judge.
    NobodyKnows,
}

impl EndCause {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::WaitedOut => "waited_out",
            Self::CutOff => "cut_off",
            Self::Crashes => "crashes",
            Self::MainGone => "main_gone",
            Self::NobodyKnows => "nobody_knows",
        }
    }
}

/// What a pass looks for, in this order: a cancel wins over an end time nobody
/// has stored yet, and an overdue task whose holder also died ends once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Cancelled,
    Overdue,
    Lapsed,
    MainGone,
    NobodyKnows,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::Cancelled,
        Self::Overdue,
        Self::Lapsed,
        Self::MainGone,
        Self::NobodyKnows,
    ];
}

/// How far a kind has been looked through since the timer last ran out.
#[derive(Default)]
struct Walk {
    after: Option<FoundCursor>,
    /// It came to the end once. It goes on with each pass, but calls for none.
    done: bool,
    /// The last look failed, and that was logged.
    failing: bool,
}

impl Walk {
    fn go_on(&mut self, next: Option<FoundCursor>) {
        self.done |= next.is_none();
        self.after = next;
    }
}

/// The look for waiting work that needs a model or judge no main knows.
#[derive(Default)]
struct Unknown {
    begun: Option<Instant>,
    /// The kinds with such a model or judge, whose tasks are still to be looked
    /// at.
    left: VecDeque<WaitingKind>,
    /// How far the first of them has been.
    after: Option<FoundCursor>,
}

/// Puts work back into the line whose holder is gone, and ends what can't go
/// on. Every main has one, and between a look and each write another may have
/// been first: every write asks again.
pub(crate) struct CleanUp {
    store: Arc<dyn Storage>,
    runs: Arc<dyn CleanUpRuns>,
    contact: Arc<Contact>,
    name: String,
    holder: Holder,
    /// How long a main's claim lasts. No call of the database is waited for
    /// longer.
    ttl: Duration,
    every: Duration,
    walks: [Walk; Kind::ALL.len()],
    unknown: Unknown,
    /// What couldn't be read, each logged once.
    unread: HashSet<String>,
}

impl CleanUp {
    /// The clean-up of the main `name`, whose `process` is new at each of its
    /// starts and whose claims last `ttl`.
    pub(crate) fn new(
        store: Arc<dyn Storage>, runs: Arc<dyn CleanUpRuns>, contact: Arc<Contact>, name: &str,
        process: &str, ttl: Duration,
    ) -> Self {
        Self {
            store,
            runs,
            contact,
            name: name.to_string(),
            holder: Holder::Main {
                name: name.to_string(),
                process: process.to_string(),
            },
            ttl,
            every: EVERY,
            walks: Default::default(),
            unknown: Unknown::default(),
            unread: HashSet::new(),
        }
    }

    /// Runs a pass at once, and each next one 10 s after the last ended, or at
    /// once when that one left work. Until the returned task is aborted: a
    /// claim it held then runs out and counts no crash.
    pub(crate) fn spawn(mut self) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                if !self.pass().await {
                    tokio::time::sleep(self.every).await;
                }
            }
        })
    }

    /// Looks at up to 64 tasks of each kind, behind those of the pass before.
    /// Whether some are left to look at now. A failure is logged and leaves its
    /// kind for later; when the database doesn't answer, the pass ends.
    pub(crate) async fn pass(&mut self) -> bool {
        for kind in Kind::ALL {
            let looked = self.look(kind).await;
            let walk = &mut self.walks[kind as usize];
            let Err(error) = looked else {
                walk.failing = false;
                continue;
            };
            walk.done = true;
            if !walk.failing {
                tracing::warn!(?kind, %error, "the clean-up could not go on");
                walk.failing = true;
            }
            if Self::is_timeout(&error) {
                self.end_round();
                return false;
            }
        }
        let more = self.walks.iter().any(|walk| !walk.done);
        if !more {
            self.end_round();
        }
        more
    }

    /// Waits `every` after a pass instead of 10 s.
    #[cfg(test)]
    pub(super) fn every(mut self, every: Duration) -> Self {
        self.every = every;
        self
    }

    fn end_round(&mut self) {
        for walk in &mut self.walks {
            walk.done = false;
        }
    }

    async fn look(&mut self, kind: Kind) -> Result<(), EngineError> {
        match kind {
            Kind::Cancelled => self.end_cancelled().await,
            Kind::Overdue => self.end_overdue().await,
            Kind::Lapsed => self.free_lapsed().await,
            Kind::MainGone => self.end_tied_to_gone().await,
            Kind::NobodyKnows => self.end_unknown().await,
        }
    }

    /// Ends waiting tasks whose cancel was asked for: whoever took the request
    /// died before it ended them.
    async fn end_cancelled(&mut self) -> Result<(), EngineError> {
        let after = self.walks[Kind::Cancelled as usize].after.clone();
        let look = self.store.cancelled_waiting(after.as_ref(), PAGE);
        let found = self.call(look).await?;
        for task in &found.tasks {
            let ended = self
                .end_waiting(task, EndCause::Cancelled, |_| RunEnd::Cancelled)
                .await;
            self.note(&task.id, ended)?;
        }
        self.walks[Kind::Cancelled as usize].go_on(found.next);
        Ok(())
    }

    /// Ends tasks whose end time has passed: a held one with its holder's token,
    /// which had 30 s more to stop.
    async fn end_overdue(&mut self) -> Result<(), EngineError> {
        let after = self.walks[Kind::Overdue as usize].after.clone();
        let look = self.store.overdue(after.as_ref(), PAGE);
        let found = self.call(look).await?;
        for task in &found.tasks {
            let (id, ended) = match task {
                OverdueTask::Waiting(task) => {
                    let end = |row: &Task| RunEnd::Expired(row.waited_out_error());
                    let ended = self.end_waiting(task, EndCause::WaitedOut, end).await;
                    (&task.id, ended)
                }
                // Its holder may have ended it while the database was out of
                // reach.
                OverdueTask::Held(_) if !self.contact.settled(OverdueTask::HOLDER_GRACE) => {
                    continue;
                }
                OverdueTask::Held(claim) => {
                    let end = |row: &Task| RunEnd::Expired(row.cut_off_error());
                    let ended = self.end_held(claim, EndCause::CutOff, end).await;
                    (&claim.task_id, ended)
                }
            };
            self.note(id, ended)?;
        }
        self.walks[Kind::Overdue as usize].go_on(found.next);
        Ok(())
    }

    /// Frees tasks whose claim has run out, at the place where they are.
    async fn free_lapsed(&mut self) -> Result<(), EngineError> {
        let after = self.walks[Kind::Lapsed as usize].after.clone();
        let look = self.store.lapsed(after.as_ref(), PAGE);
        let found = self.call(look).await?;
        for task in &found.tasks {
            let freed = self.free(&task.claim).await;
            self.note(&task.claim.task_id, freed)?;
        }
        self.walks[Kind::Lapsed as usize].go_on(found.next);
        Ok(())
    }

    async fn free(&self, claim: &HeldClaim) -> Result<(), EngineError> {
        let id = &claim.task_id;
        // A claim that ran out while the database was out of reach for
        // everyone hasn't run out for want of its holder.
        let lasts = match claim.holder {
            Some(Holder::Main { .. }) => self.ttl,
            Some(Holder::Helper { .. }) => HELPER_LEASE,
            None => HELPER_LEASE.max(self.ttl),
        };
        if !self.contact.settled(lasts) || self.runs.held_tokens().contains(&claim.token) {
            return Ok(());
        }
        let freed = Freed::lapsed(claim.place.clone());
        match self.call(self.store.free(id, &claim.token, &freed)).await? {
            FreeEnd::Freed => {
                let holder = match &claim.holder {
                    Some(Holder::Main { name, .. } | Holder::Helper { name, .. }) => name,
                    None => "unknown",
                };
                tracing::info!(task = %id, holder, "a claim ran out; its task waits again");
                Ok(())
            }
            FreeEnd::ThirdCrash => {
                let end = |_: &Task| RunEnd::Crashed(Scheduler::crashes_error());
                self.end_held(claim, EndCause::Crashes, end).await
            }
            FreeEnd::NotHeld | FreeEnd::CancelRequested => Ok(()),
        }
    }

    /// Ends waiting tasks whose input is local to a main that is gone.
    async fn end_tied_to_gone(&mut self) -> Result<(), EngineError> {
        let kind = Kind::MainGone as usize;
        let Some(others) = self.other_mains().await? else {
            self.walks[kind].go_on(None);
            return Ok(());
        };
        let mut alive: Vec<String> = others.into_iter().map(|main| main.node.name).collect();
        alive.push(self.name.clone());
        let after = self.walks[kind].after.clone();
        let look = self.store.tied_to_gone(&alive, after.as_ref(), PAGE);
        let found = self.call(look).await?;
        if found.tasks.is_empty() {
            self.walks[kind].go_on(found.next);
            return Ok(());
        }
        // A main that came since the first read has its row before the tasks it
        // takes.
        let Some(others) = self.other_mains().await? else {
            self.walks[kind].go_on(None);
            return Ok(());
        };
        let came = |name: &str| others.iter().any(|main| main.node.name == name);
        for tied in found.tasks.iter().filter(|tied| !came(&tied.pin)) {
            let ended = self.end_tied(&tied.task, &tied.pin).await;
            self.note(&tied.task.id, ended)?;
        }
        self.walks[kind].go_on(found.next);
        Ok(())
    }

    async fn end_tied(&self, task: &WaitingTask, main: &str) -> Result<(), EngineError> {
        let Some(stored) = self.call(self.store.task_input(&task.id)).await? else {
            return Ok(());
        };
        let error = TaskError::fetch(format!(
            "the input {} `{main}`, which is gone; submit it again",
            stored.input.tie()
        ));
        self.end_waiting(task, EndCause::MainGone, |_| RunEnd::Unrunnable(error))
            .await
    }

    /// Ends waiting tasks that no main can go on with. Which models and judges
    /// nobody knows is looked at once a minute at most; then the tasks that
    /// need one, each decided by the stages it still has to run.
    async fn end_unknown(&mut self) -> Result<(), EngineError> {
        if self.unknown.left.is_empty() {
            self.look_for_unknown().await?;
        }
        if let Some(kind) = self.unknown.left.front().cloned() {
            self.end_unknown_of(&kind).await?;
        }
        self.walks[Kind::NobodyKnows as usize].done = self.unknown.left.is_empty();
        Ok(())
    }

    async fn look_for_unknown(&mut self) -> Result<(), EngineError> {
        let begun = self.unknown.begun;
        if begun.is_some_and(|begun| begun.elapsed() < UNKNOWN_EVERY) || !self.may_judge_mains() {
            return Ok(());
        }
        let now = Instant::now();
        // Before who knows what: a main that starts now is there before the
        // tasks it takes.
        let kinds = self.call(self.store.waiting_kinds()).await?;
        let Some(known) = self.known_to_mains().await? else {
            return Ok(());
        };
        self.unknown.begun = Some(now);
        for kind in kinds {
            if self.needs_unknown(&kind, &known).await? {
                self.unknown.left.push_back(kind);
            }
        }
        Ok(())
    }

    /// Whether a task of `kind` may need what isn't `known`. A revision that
    /// isn't stored or can't be read is left to a run, which fails its task.
    async fn needs_unknown(
        &mut self, kind: &WaitingKind, known: &Known,
    ) -> Result<bool, EngineError> {
        if kind
            .judge
            .as_ref()
            .is_some_and(|judge| !known.has_judge(judge))
        {
            return Ok(true);
        }
        match self.call(self.runs.models(kind)).await {
            Ok(models) => Ok(models.iter().any(|model| !known.has_model(model))),
            Err(error) => {
                self.note(&kind.revision, Err(error))?;
                Ok(false)
            }
        }
    }

    /// Looks at the next tasks of `kind`, the first one left.
    async fn end_unknown_of(&mut self, kind: &WaitingKind) -> Result<(), EngineError> {
        let after = self.unknown.after.clone();
        let look = self.store.waiting_of(&kind.revision, after.as_ref(), PAGE);
        let found = self.call(look).await?;
        let Some(known) = self.known_to_mains().await? else {
            self.unknown.left.clear();
            self.unknown.after = None;
            return Ok(());
        };
        let tasks = found.tasks.iter();
        for task in tasks.filter(|task| task.kind == kind.kind && task.judge == kind.judge) {
            let ended = self.end_if_unknown(task, &known).await;
            self.note(&task.id, ended)?;
        }
        if found.next.is_none() {
            self.unknown.left.pop_front();
        }
        self.unknown.after = found.next;
        Ok(())
    }

    async fn end_if_unknown(&self, task: &WaitingTask, known: &Known) -> Result<(), EngineError> {
        let judge = task.judge.as_ref().filter(|judge| !known.has_judge(judge));
        let missing = match judge {
            Some(judge) => Some(Missing::Judge(judge.clone())),
            None => {
                let models = self.call(self.runs.unfinished_models(task)).await?;
                let model = models.into_iter().find(|model| !known.has_model(model));
                model.map(Missing::Model)
            }
        };
        let Some(missing) = missing else {
            return Ok(());
        };
        let end = |_: &Task| RunEnd::Unrunnable(missing.into());
        self.end_waiting(task, EndCause::NobodyKnows, end).await
    }

    /// What this main and every other one that isn't gone knows. `None` when
    /// that can't be told now.
    async fn known_to_mains(&mut self) -> Result<Option<Known>, EngineError> {
        let Some(others) = self.other_mains().await? else {
            return Ok(None);
        };
        let mut known = self.runs.known();
        for SeenNode { node, .. } in others {
            let Some(knows) = node.models_json.as_deref().and_then(Known::from_json) else {
                if self.unread.insert(format!("main {}", node.name)) {
                    tracing::warn!(main = %node.name, "what this main can run can't be read; no task fails for a missing model while it is there");
                }
                return Ok(None);
            };
            known.add(knows);
        }
        Ok(Some(known))
    }

    /// Whether this main was in touch with the database for as long as it takes
    /// to be gone. On a database only one main uses there is nothing to wait
    /// for.
    fn may_judge_mains(&self) -> bool {
        !self.store.several_mains() || self.contact.settled(Node::GONE_AFTER)
    }

    /// The other mains that aren't gone, a stopped one too: it may come back.
    /// `None` while [`CleanUp::may_judge_mains`] says no.
    async fn other_mains(&self) -> Result<Option<Vec<SeenNode>>, EngineError> {
        if !self.store.several_mains() {
            return Ok(Some(Vec::new()));
        }
        if !self.may_judge_mains() {
            return Ok(None);
        }
        let mut nodes = self.call(self.store.nodes()).await?;
        nodes.retain(|seen| {
            seen.node.kind == NodeKind::Main && !seen.is_gone() && seen.node.name != self.name
        });
        Ok(Some(nodes))
    }

    /// Takes the waiting `task` to its end and ends it as `end` says of its
    /// row. It is read first: one that can't be read isn't taken.
    async fn end_waiting(
        &self, task: &WaitingTask, cause: EndCause, end: impl FnOnce(&Task) -> RunEnd,
    ) -> Result<(), EngineError> {
        let Some(row) = self.call(self.store.get_task(&task.id)).await? else {
            return Ok(());
        };
        let token = uuid::Uuid::new_v4().to_string();
        let lease = TaskLease {
            token: &token,
            holder: &self.holder,
            ttl: self.ttl,
        };
        let reason = match cause {
            EndCause::Cancelled => EndReason::Cancelled,
            EndCause::WaitedOut => EndReason::Overdue,
            EndCause::CutOff | EndCause::Crashes | EndCause::MainGone | EndCause::NobodyKnows => {
                EndReason::Unrunnable
            }
        };
        let take = self.store.take_to_end(task, &lease, reason);
        if self.call(take).await?.is_none() {
            return Ok(());
        }
        let end = self.runs.end(&row, &token, end(&row), &task.place, cause);
        self.call(end).await?;
        Ok(())
    }

    /// Ends the task of `claim` with its holder's token.
    async fn end_held(
        &self, claim: &HeldClaim, cause: EndCause, end: impl FnOnce(&Task) -> RunEnd,
    ) -> Result<(), EngineError> {
        let Some(row) = self.call(self.store.get_task(&claim.task_id)).await? else {
            return Ok(());
        };
        let end = self
            .runs
            .end(&row, &claim.token, end(&row), &claim.place, cause);
        self.call(end).await?;
        Ok(())
    }

    /// Logs what went wrong with the task `id` (or the revision), so that the
    /// pass goes on behind it. What can't be read is logged once and stays as it
    /// is: it is damaged, or a newer Apollo's. Only a database that doesn't
    /// answer is an error.
    fn note(&mut self, id: &str, ended: Result<(), EngineError>) -> Result<(), EngineError> {
        let Err(error) = ended else {
            return Ok(());
        };
        match &error {
            _ if Self::is_timeout(&error) => return Err(error),
            // Others wrote it at the same moment.
            EngineError::Storage(StorageError::Contended(_)) => {}
            EngineError::Precondition(_)
            | EngineError::Storage(
                StorageError::Corrupt(_)
                | StorageError::Undecodable(_)
                | StorageError::Serde(_)
                | StorageError::State(_),
            ) => {
                if self.unread.insert(id.to_string()) {
                    tracing::warn!(%id, %error, "the clean-up can't read this; leaving it as it is");
                }
            }
            _ => tracing::warn!(%id, %error, "the clean-up could not end or free a task"),
        }
        Ok(())
    }

    fn is_timeout(error: &EngineError) -> bool {
        matches!(error, EngineError::Storage(StorageError::Timeout(_)))
    }

    /// `call` within the length of a claim. Its answer counts for the contact
    /// with the database.
    async fn call<T, E: Into<EngineError>>(
        &self, call: impl Future<Output = Result<T, E>>,
    ) -> Result<T, EngineError> {
        self.contact.call(self.ttl, call).await
    }
}
