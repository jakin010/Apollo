use apollo_domain::task::Task;
use apollo_storage::dto::Freed;

use super::Claim;
use crate::scheduler::Start;

/// Says which new tasks start at once, and runs them. The others go into the
/// line without a claim. A submission hands its task over as soon as it is
/// stored, whether or not its caller still waits for it.
pub(crate) trait RunsSubmitted: Send + Sync {
    /// What the new `task`, whose plan runs `models`, needs to start now. `None`
    /// when it has to wait: it can't run here now, or older work goes first.
    /// Dropped, it goes to the work that waits.
    fn start_now(&self, task: &Task, models: &[String]) -> Option<Start>;

    /// Runs the task just stored under `claim`.
    fn run_submitted(&self, task: &Task, claim: Claim, start: Start);

    /// Gives back the claim `token` on the task `task_id`, as `freed` says. Its
    /// store timed out and may still land: held by nobody, it would wait for the
    /// claim's end.
    fn give_up(&self, task_id: &str, token: String, freed: Freed);

    /// A task was put into the line.
    fn task_waits(&self);
}
