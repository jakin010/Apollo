use apollo_domain::TaskState;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{TaskKind, WorkClass};

/// A task a claim may take (see [`LeaseStore::claimable_tasks`]).
///
/// [`LeaseStore::claimable_tasks`]: crate::LeaseStore::claimable_tasks
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimable {
    pub id: String,
    pub state: TaskState,
    pub created_at: i64,
    pub kind: TaskKind,
    /// The judge of a Judge task.
    pub judge: Option<JudgeName>,
    pub class: WorkClass,
    /// The node its input is local to, when that's another node whose lease
    /// ended more than the grace ago: the task can only be failed. (Never for
    /// a cancelled task: finishing it as cancelled reads no input.)
    pub abandoned_pin: Option<String>,
    /// Its input is local to this node: nobody else can run it.
    pub pinned_here: bool,
    /// Its deadline has passed on the database's clock.
    pub past_deadline: bool,
    /// Nobody has held it for more than half the grace (or ever): an instance
    /// that has its judge takes it now, with room or without, before another
    /// takes it for a task nobody can run.
    pub half_grace: bool,
    /// Nobody has held it for more than the grace (or ever, since leases):
    /// if no instance that looked could run it, none will.
    pub stale: bool,
}
