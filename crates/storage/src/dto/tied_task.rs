use super::WaitingTask;

/// A waiting task whose input is local to one main.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiedTask {
    pub task: WaitingTask,
    /// The name of that main.
    pub pin: String,
}
