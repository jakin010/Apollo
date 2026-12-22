use apollo_domain::task::{Task, TaskKind, TaskState};

pub(crate) trait TaskExt {
    /// Whether a judgement is stored with the task: its row and its judgement
    /// are written together.
    fn has_judgement(&self) -> bool;
}

impl TaskExt for Task {
    fn has_judgement(&self) -> bool {
        self.kind == TaskKind::Judge && self.state == TaskState::Completed
    }
}
