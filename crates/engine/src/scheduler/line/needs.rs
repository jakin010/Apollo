use std::collections::{HashMap, HashSet};
use std::time::Duration;

use apollo_storage::dto::WaitingTask;
use tokio::time::Instant;

/// Which models the next stage of each task needs whose results an asker read.
/// It says what a task needs, not what the asker has, and a task's results
/// change only while it is held, which changes its `changes`. So an entry stays
/// right as long as the task waits.
///
/// It has no fixed size. If it dropped entries when full, it would forget the
/// front of a long line while it reads the back, and never get past it.
pub(crate) struct Needs {
    tasks: HashMap<String, Need>,
    /// Counts the checks: the number beside an entry is that of its last one.
    checks: u64,
    reads_left: usize,
    /// A walk read results since the last check.
    read: bool,
    checked: Instant,
}

struct Need {
    changes: i64,
    needed: Needed,
    /// The number of the only snapshot it holds for; `None`: any.
    only_for: Option<u64>,
    checked: u64,
}

/// What the stored results of a waiting task say.
#[derive(Clone)]
pub(crate) enum Needed {
    /// Its next stage needs these models.
    Models(Vec<String>),
    /// They can't be read, whatever the asker has.
    Unreadable,
}

impl Needs {
    /// How many tasks' results one walk reads at most.
    pub(crate) const READS: usize = 64;

    /// How many entries one check asks about: more than a walk adds, so the
    /// entries of tasks that others took go faster than new ones come.
    const CHECKED: usize = 4 * Self::READS;

    /// How often it is checked while no walk reads anything.
    const CHECK_EVERY: Duration = Duration::from_secs(10);

    pub(super) fn begin_walk(&mut self) {
        self.reads_left = Self::READS;
    }

    /// What `task` was found to need, on the snapshot `generation`.
    pub(crate) fn of(&self, task: &WaitingTask, generation: u64) -> Option<&Needed> {
        let need = self.tasks.get(&task.id)?;
        let holds =
            need.changes == task.changes && need.only_for.is_none_or(|only| only == generation);
        holds.then_some(&need.needed)
    }

    /// Whether this walk may read the results of one more task.
    pub(crate) fn may_read(&self) -> bool {
        self.reads_left > 0
    }

    pub(crate) fn count_read(&mut self) {
        self.reads_left = self.reads_left.saturating_sub(1);
    }

    /// Keeps what a read of `task` said; `only_for` when that holds for one
    /// snapshot only.
    pub(crate) fn keep(&mut self, task: &WaitingTask, needed: Needed, only_for: Option<u64>) {
        self.read = true;
        self.checks += 1;
        let need = Need {
            changes: task.changes,
            needed,
            only_for,
            checked: self.checks,
        };
        self.tasks.insert(task.id.clone(), need);
    }

    /// The asker took the task `id`.
    pub(super) fn forget(&mut self, id: &str) {
        self.tasks.remove(id);
    }

    /// The tasks, each an id with its `changes`, to ask the database about now:
    /// those checked longest ago. Empty when no check is due.
    pub(super) fn to_check(&self) -> Vec<(String, i64)> {
        if !self.read && self.checked.elapsed() < Self::CHECK_EVERY {
            return Vec::new();
        }
        let mut tasks: Vec<_> = self.tasks.iter().collect();
        tasks.sort_unstable_by_key(|(_, need)| need.checked);
        tasks.truncate(Self::CHECKED);
        tasks
            .into_iter()
            .map(|(id, need)| (id.clone(), need.changes))
            .collect()
    }

    /// Of the `asked` tasks only `waiting` still wait unchanged: the others go.
    pub(super) fn check(&mut self, asked: &[(String, i64)], waiting: Vec<(String, i64)>) {
        self.read = false;
        self.checked = Instant::now();
        let waiting: HashSet<(String, i64)> = waiting.into_iter().collect();
        for task in asked {
            if !waiting.contains(task) {
                self.tasks.remove(&task.0);
            } else if let Some(need) = self.tasks.get_mut(&task.0) {
                self.checks += 1;
                need.checked = self.checks;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.tasks.len()
    }
}

impl Default for Needs {
    fn default() -> Self {
        Self {
            tasks: HashMap::new(),
            checks: 0,
            reads_left: 0,
            read: false,
            checked: Instant::now(),
        }
    }
}
