use super::Claim;

/// Runs the tasks this node's submissions store, each under the claim its
/// submission took. A submission hands its task over as soon as it is
/// stored, whether or not its caller still waits for it.
pub(crate) trait RunsSubmitted: Send + Sync {
    /// Runs the stored task `task_id` under `claim`; its place in the
    /// admission is held already.
    fn run_submitted(&self, task_id: &str, claim: Claim);
}
