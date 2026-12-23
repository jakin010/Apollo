/// How much of a task [`Tasks::get`](super::Tasks::get) reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskView {
    /// The task and its results, without its input.
    Default,
    /// The task, its results and its input; a judge's input is never read.
    Full,
    /// As `Default`, with each done result's `triggered`, its scan's
    /// segments and its roll-up worked out again against the thresholds in
    /// force now (the live ThresholdSet). A judge reads as in `Default`.
    CurrentThresholds,
}
