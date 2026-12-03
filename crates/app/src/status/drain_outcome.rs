use serde::{Deserialize, Serialize};

/// What `apollo drain` (or `--undo`) did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DrainOutcome {
    /// Out of rotation now.
    pub drained: bool,
    /// Whether this request changed that.
    pub changed: bool,
    /// The phase now: `serving`, or `starting`, `draining` or `stopping`.
    pub phase: String,
    /// Ready for work now (what `/readyz` answers).
    pub ready: bool,
}
