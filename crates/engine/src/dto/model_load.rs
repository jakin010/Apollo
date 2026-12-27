use super::Preload;

/// One model, as the verbose readiness answer shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLoad {
    pub label: String,
    /// `keep_in_memory`: loaded at startup, and readiness waits for it.
    pub pinned: bool,
    pub preload: Preload,
    /// The interactive tasks that run here and use it, and its `max_pending`
    /// (0 = none).
    pub admitted: usize,
    pub max_pending: usize,
}
