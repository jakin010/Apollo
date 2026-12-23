use super::Claim;

/// Runs the tasks this node's submissions store, each under the claim its
/// submission took. A submission hands its task over as soon as it is
/// stored, whether or not its caller still waits for it.
pub(crate) trait RunsSubmitted: Send + Sync {
    /// Runs the stored task `task_id` under `claim`; its place in the
    /// admission is held already.
    fn run_submitted(&self, task_id: &str, claim: Claim);

    /// Gives up the claim `token` on the task `task_id`, whose store timed out
    /// and may still land: a task stored under a claim that nobody holds would
    /// wait for the next start.
    fn give_up(&self, task_id: &str, token: String);
}
