/// Whether a judge can take work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeState {
    Ready,
    /// Its language model is loading again.
    Loading,
    /// It can't take work, and why.
    Unavailable(String),
}
