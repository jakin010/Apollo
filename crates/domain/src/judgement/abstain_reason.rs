use serde::{Deserialize, Serialize};

/// Why a label or a whole set has no score.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbstainReason {
    /// The label has evidence, but no reading of it.
    NoSignal,
    /// Only an LLM can score it, and the judge has none.
    NeedsModel,
    /// The LLM would have seen too little of the subject.
    LowCoverage,
    /// The LLM couldn't decide.
    Unsure,
}
