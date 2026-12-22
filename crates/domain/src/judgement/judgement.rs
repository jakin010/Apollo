use std::fmt;

use serde::{Deserialize, Serialize};

use super::{Coverage, JudgedSet, ReviewEntry};
use crate::privacy::SecretId;

/// What a judge concluded about one subject, as it is stored.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Judgement {
    /// In the policy's order.
    pub sets: Vec<JudgedSet>,
    /// Every field and part, the first to look at first.
    pub review: Vec<ReviewEntry>,
    /// `None` when no tier was reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// Too much went unread. It stands beside the tier, never instead of it.
    pub low_coverage: bool,
    pub coverage: Coverage,
    pub policy_revision: String,
    /// The LLM's; `None` for a rule judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_revision: Option<String>,
    /// `None` for a rule judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_revision: Option<String>,
    /// The secret its audit sample was drawn with. Stored only: no reply shows
    /// it.
    pub secret_id: SecretId,
}

// The judgement says what the subject is thought to be: only counts, the tier
// and the revisions are shown.
impl fmt::Debug for Judgement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            sets,
            review,
            tier,
            low_coverage,
            coverage,
            policy_revision,
            model_revision,
            judge_revision,
            secret_id,
        } = self;
        let labels: usize = sets.iter().map(|set| set.labels.len()).sum();
        f.debug_struct("Judgement")
            .field("sets", &sets.len())
            .field("labels", &labels)
            .field("review", &review.len())
            .field("unread", &coverage.unread.len())
            .field("tier", tier)
            .field("low_coverage", low_coverage)
            .field("policy_revision", policy_revision)
            .field("model_revision", model_revision)
            .field("judge_revision", judge_revision)
            .field("secret_id", secret_id)
            .finish()
    }
}
