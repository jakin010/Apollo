use apollo_domain::TaskState;

/// A task a claim may take (see [`LeaseStore::claimable_tasks`]).
///
/// [`LeaseStore::claimable_tasks`]: crate::LeaseStore::claimable_tasks
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimable {
    pub id: String,
    pub state: TaskState,
    pub created_at: i64,
    /// The node its input is local to, when that's another node whose lease
    /// ended more than the grace ago: the task can only be failed. (Never for
    /// a cancelled task: finishing it as cancelled reads no input.)
    pub abandoned_pin: Option<String>,
    /// Its input is local to this node: nobody else can run it.
    pub pinned_here: bool,
    /// Nobody has held it for more than the grace (or ever, since leases):
    /// if no instance that looked could run it, none will.
    pub stale: bool,
}
