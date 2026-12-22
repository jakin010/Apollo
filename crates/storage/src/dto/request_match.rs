use apollo_domain::privacy::SecretId;
use apollo_domain::task::TaskKind;

/// The task an owner's `request_id` belongs to, from
/// [`TaskStore::task_by_request`](crate::store::TaskStore::task_by_request).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestMatch {
    pub task_id: String,
    pub kind: TaskKind,
    /// The task is a tombstone.
    pub deleted: bool,
    /// The stored `request_hash`: the same hash is a repeat of the request,
    /// another one a conflict.
    pub request_hash: Option<String>,
    /// Names the secret that made the task's keyed hashes; `None` for a
    /// Classify task, which has none.
    pub secret_id: Option<SecretId>,
}
