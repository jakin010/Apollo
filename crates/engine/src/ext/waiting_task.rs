use apollo_domain::task::{RunProfile, Task};
use apollo_storage::dto::WaitingTask;

pub(crate) trait WaitingTaskExt {
    /// The task as far as the line shows it: enough to read its revision and
    /// its stored results.
    fn as_task(&self) -> Task;
}

impl WaitingTaskExt for WaitingTask {
    fn as_task(&self) -> Task {
        Task {
            judge: self.judge.clone(),
            ..Task::new(
                &self.id,
                self.kind,
                &self.revision,
                RunProfile::Normal,
                None,
            )
        }
    }
}
