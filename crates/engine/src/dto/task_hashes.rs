/// Which of a finished task's PDQ hashes
/// [`Engine::blocklist_add_task`](crate::Engine::blocklist_add_task) adds; the
/// default selects all of them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskHashes {
    /// Only the hashes of this model's results (by label); `None` for every
    /// result's.
    pub model: Option<String>,
    /// Only these of the selected hashes, in this order (either case, each
    /// once); empty for all of them.
    pub hashes: Vec<String>,
    /// Only a video's frame hashes taken from `.0` to `.1` seconds into it
    /// (both included), leaving out an image's hash; `None` for no time
    /// filter.
    pub between: Option<(f64, f64)>,
}
