/// The task an owner's `request_id` belongs to, from
/// [`TaskStore::task_by_request`](crate::store::TaskStore::task_by_request).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestMatch {
    pub task_id: String,
    /// The stored `request_hash`: the same hash is a repeat of the request,
    /// another one a conflict.
    pub request_hash: Option<String>,
}
