use std::collections::HashMap;
use std::fmt;

use apollo_domain::judgement::AbstainReason;

/// What an LLM says of a subject's labels.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct LlmScores {
    pub model_revision: String,
    pub judge_revision: String,
    /// The LLM would have seen too little of the subject.
    pub low_coverage: bool,
    /// How many fields and parts it saw only some of.
    pub cut: u32,
    /// How many fields and parts were kept from it.
    pub withheld: u32,
    /// By set, then by label.
    labels: HashMap<String, HashMap<String, LlmScore>>,
}

/// What an LLM says of one label.
#[derive(Clone, Copy, PartialEq)]
pub enum LlmScore {
    Score(f32),
    Abstained(AbstainReason),
}

impl LlmScores {
    /// Without any label, and with everything shown to the LLM.
    pub fn new(model_revision: String, judge_revision: String) -> Self {
        Self {
            model_revision,
            judge_revision,
            low_coverage: false,
            cut: 0,
            withheld: 0,
            labels: HashMap::new(),
        }
    }

    /// Replaces what was set for the label before.
    pub fn set(&mut self, set: &str, label: &str, score: LlmScore) {
        let labels = self.labels.entry(set.to_string()).or_default();
        labels.insert(label.to_string(), score);
    }

    pub(super) fn get(&self, set: &str, label: &str) -> Option<LlmScore> {
        self.labels.get(set)?.get(label).copied()
    }
}

// The scores say what the subject is thought to be, so only their number is
// shown.
impl fmt::Debug for LlmScores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            model_revision,
            judge_revision,
            low_coverage,
            cut,
            withheld,
            labels,
        } = self;
        let labels: usize = labels.values().map(HashMap::len).sum();
        f.debug_struct("LlmScores")
            .field("model_revision", model_revision)
            .field("judge_revision", judge_revision)
            .field("low_coverage", low_coverage)
            .field("cut", cut)
            .field("withheld", withheld)
            .field("labels", &labels)
            .finish()
    }
}
