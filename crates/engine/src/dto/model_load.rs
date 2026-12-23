use super::Preload;

/// One model, as the verbose readiness answer shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLoad {
    pub label: String,
    /// `keep_in_memory`: loaded at startup, and readiness waits for it.
    pub pinned: bool,
    pub preload: Preload,
    /// Interactive inputs in flight that run it, and its `max_pending`
    /// (0 = none).
    pub admitted: usize,
    pub max_pending: usize,
}
