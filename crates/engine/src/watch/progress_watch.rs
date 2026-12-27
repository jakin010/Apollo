use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;

use apollo_domain::TaskState;
use apollo_domain::slot::Slot;
use apollo_domain::task::{Progress, Task};
use apollo_storage::StorageError;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;

use crate::error::EngineError;

/// How long a watch waits for a bump before reading the task row again.
const REREAD: Duration = Duration::from_secs(2);

/// The same where no other instance shares the database: for a write that
/// landed but reported an error, which nobody announced.
const REREAD_ALONE: Duration = Duration::from_secs(5);

/// A stored change to a task, announced to its watchers once per write: the
/// slots one `write_batch` wrote, each with whether it has finished, or none
/// for any other change (a state move, a cancel, a finish, cleared results).
#[derive(Debug, Clone)]
pub(crate) struct WatchBump {
    pub(crate) task_id: Arc<str>,
    pub(crate) slots: Arc<[(Slot, bool)]>,
}

impl WatchBump {
    /// The bump of a `write_batch` of `updates` that wrote.
    pub(crate) fn batch(task_id: &str, updates: &[(Slot, Update)]) -> Self {
        Self {
            task_id: Arc::from(task_id),
            slots: updates
                .iter()
                .map(|(slot, update)| (slot.clone(), update.state.is_finished()))
                .collect(),
        }
    }

    /// The bump of a change that wrote no slot.
    pub(crate) fn task(task_id: &str) -> Self {
        Self {
            task_id: Arc::from(task_id),
            slots: Arc::from([]),
        }
    }
}

/// Why a watch looks at its task again.
enum Change {
    Bumped(Arc<[(Slot, bool)]>),
    /// No bump came in time, or the bumps ended: another instance may have
    /// written the task.
    Unannounced,
    /// Bumps were dropped before this watch read them.
    Missed,
}

/// Follows one task: [`ProgressWatch::next`] yields its [`Progress`] now, then
/// once per [`WatchBump`] of the task, and `None` once it has yielded the task
/// finished (or the task is gone).
///
/// The results are read once, when the watch starts; after that each bump's
/// slots keep the step counts, so a bump reads the task row alone. The results
/// are read again only when the task has finished, when bumps were missed, or
/// when the row changed without a bump (another instance runs the task).
///
/// [`ProgressWatch::with_queue_position`] adds how many tasks wait before a
/// waiting one. Without it that is 0.
pub struct ProgressWatch {
    store: Arc<dyn Storage>,
    id: String,
    bumps: broadcast::Receiver<WatchBump>,
    /// Whether it asks for the position of a waiting task.
    tells_position: bool,
    /// The position last read; kept while it can't be read.
    queue_position: u32,
    reread: Duration,
    /// How long one store read may take (`None`: no limit).
    read_limit: Option<Duration>,
    /// Every slot written so far, and whether it has finished; `None` until
    /// the first `next`.
    slots: Option<BTreeMap<Slot, bool>>,
    /// The task row last yielded.
    last: Option<Task>,
    done: bool,
    closed: bool,
}

impl ProgressWatch {
    /// A watch of the task `id`. `bumps` is subscribed before the watch reads
    /// anything, so no write after it is missed.
    pub(crate) fn new(
        store: Arc<dyn Storage>, id: &str, bumps: broadcast::Receiver<WatchBump>,
    ) -> Self {
        Self {
            reread: if store.several_mains() {
                REREAD
            } else {
                REREAD_ALONE
            },
            store,
            id: id.to_string(),
            bumps,
            tells_position: false,
            queue_position: 0,
            read_limit: None,
            slots: None,
            last: None,
            done: false,
            closed: false,
        }
    }

    /// This watch, which also asks how many tasks wait before a waiting one,
    /// each time it reads the task, and yields when that changed.
    pub(crate) fn with_queue_position(mut self) -> Self {
        self.tells_position = true;
        self
    }

    /// This watch, its every store read failing with a storage timeout once
    /// `limit` passes, so a stalled database ends it instead of silencing it.
    pub(crate) fn with_read_limit(mut self, limit: Option<Duration>) -> Self {
        self.read_limit = limit;
        self
    }

    /// The task's next progress; `Ok(None)` when the watch is over.
    pub async fn next(&mut self) -> Result<Option<Progress>, EngineError> {
        if self.done {
            return Ok(None);
        }
        if self.slots.is_none() {
            let Some(task) = self.read_task().await? else {
                return Ok(self.gone());
            };
            self.read_position(&task).await;
            self.read_results().await?;
            return Ok(Some(self.yielded(task)));
        }
        loop {
            let change = self.changed().await;
            if let Change::Bumped(slots) = &change {
                let known = self.slots.get_or_insert_default();
                for (slot, finished) in slots.iter() {
                    // A finished slot keeps its result, as in the store.
                    *known.entry(slot.clone()).or_default() |= *finished;
                }
            }
            let Some(task) = self.read_task().await? else {
                return Ok(self.gone());
            };
            let moved = self.read_position(&task).await;
            match change {
                // The task may have finished after this bump, and the bumps of
                // its last steps are never read: this progress is the last.
                Change::Bumped(_) if task.state.is_terminal() => {
                    self.read_results().await?;
                    return Ok(Some(self.yielded(task)));
                }
                Change::Bumped(_) => return Ok(Some(self.yielded(task))),
                Change::Missed => {
                    self.read_results().await?;
                    return Ok(Some(self.yielded(task)));
                }
                Change::Unannounced if self.last.as_ref() != Some(&task) => {
                    self.read_results().await?;
                    return Ok(Some(self.yielded(task)));
                }
                Change::Unannounced if moved => return Ok(Some(self.yielded(task))),
                Change::Unannounced if self.closed => {
                    self.done = true;
                    return Ok(None);
                }
                Change::Unannounced => {}
            }
        }
    }

    async fn read_task(&self) -> Result<Option<Task>, EngineError> {
        Self::bounded(self.read_limit, self.store.get_task(&self.id)).await
    }

    /// Reads the position of `task`, and returns whether it changed. A failure
    /// never ends the watch: the last position stands.
    async fn read_position(&mut self, task: &Task) -> bool {
        let position = if !self.tells_position || task.state != TaskState::Queued {
            0
        } else {
            match Self::bounded(self.read_limit, self.store.position(&self.id)).await {
                Ok(position) => position,
                Err(error) => {
                    tracing::debug!(task = %self.id, %error, "could not read a task's position");
                    self.queue_position
                }
            }
        };
        std::mem::replace(&mut self.queue_position, position) != position
    }

    async fn read_results(&mut self) -> Result<(), EngineError> {
        let results = Self::bounded(self.read_limit, self.store.results(&self.id)).await?;
        self.slots = Some(
            results
                .into_iter()
                .map(|(slot, update)| (slot, update.state.is_finished()))
                .collect(),
        );
        Ok(())
    }

    async fn bounded<T>(
        limit: Option<Duration>, read: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<T, EngineError> {
        let answer = match limit {
            None => read.await,
            Some(limit) => tokio::time::timeout(limit, read)
                .await
                .unwrap_or(Err(StorageError::Timeout(limit))),
        };
        Ok(answer?)
    }

    fn gone(&mut self) -> Option<Progress> {
        self.done = true;
        None
    }

    fn yielded(&mut self, task: Task) -> Progress {
        let slots = self.slots.get_or_insert_default();
        let done = slots.values().filter(|finished| **finished).count();
        let progress = Progress {
            state: task.state,
            steps_done: u32::try_from(done).unwrap_or(u32::MAX),
            steps_total: u32::try_from(slots.len()).unwrap_or(u32::MAX),
            queue_position: self.queue_position,
        };
        self.done = task.state.is_terminal();
        self.last = Some(task);
        progress
    }

    /// Wait for a bump of this task, until `reread` has passed (another
    /// instance sharing the database writes without bumping here).
    async fn changed(&mut self) -> Change {
        if self.closed {
            return Change::Unannounced;
        }
        let deadline = tokio::time::Instant::now() + self.reread;
        loop {
            match tokio::time::timeout_at(deadline, self.bumps.recv()).await {
                Err(_) => return Change::Unannounced,
                Ok(Ok(bump)) if *bump.task_id == *self.id => return Change::Bumped(bump.slots),
                Ok(Ok(_)) => {}
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => return Change::Missed,
                // No more bumps: read the task once more, then end.
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    self.closed = true;
                    return Change::Unannounced;
                }
            }
        }
    }
}
