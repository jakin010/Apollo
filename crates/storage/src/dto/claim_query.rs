use std::time::Duration;

use apollo_domain::subject::JudgeName;

use super::TaskCursor;
use crate::ClaimMode;

/// Which tasks [`LeaseStore::claimable_tasks`] returns: what the asking
/// instance may take and has room for.
///
/// [`ClaimMode::Force`] asks for every unfinished task, whatever its pin,
/// class or judge; only the two lists of ids still hold.
///
/// [`LeaseStore::claimable_tasks`]: crate::LeaseStore::claimable_tasks
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimQuery {
    pub mode: ClaimMode,
    /// The asking instance's node id.
    pub node: String,
    /// The instance's own runs: always left out.
    pub running: Vec<String>,
    /// Tasks whose model the instance lacks: left out until their cancel is
    /// requested or their deadline passes, since any instance can end them
    /// then.
    pub unrunnable: Vec<String>,
    /// How long a task nobody holds is left to an instance better placed to
    /// run it: the node it is pinned to, or one that has its judge.
    pub grace: Duration,
    /// Continue after this task (the last one of the previous page).
    pub after: Option<TaskCursor>,
    /// Page size (at least 1).
    pub limit: usize,
    /// Whether there is room for interactive Classify tasks.
    pub interactive: bool,
    /// Whether there is room for bulk Classify tasks.
    pub bulk: bool,
    /// The judges that can take another task here.
    pub judges_with_room: Vec<JudgeName>,
    /// Every judge configured here, with room or without.
    pub judges_here: Vec<JudgeName>,
}

impl ClaimQuery {
    /// The first page of the tasks `node` may take, with room for both classes
    /// of Classify tasks and no judge configured.
    pub fn new(mode: ClaimMode, node: impl Into<String>, grace: Duration, limit: usize) -> Self {
        Self {
            mode,
            node: node.into(),
            running: Vec::new(),
            unrunnable: Vec::new(),
            grace,
            after: None,
            limit,
            interactive: true,
            bulk: true,
            judges_with_room: Vec::new(),
            judges_here: Vec::new(),
        }
    }
}
