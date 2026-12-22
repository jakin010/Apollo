use std::collections::BTreeMap;

use apollo_domain::Plan;

use crate::testing::facts_with;
use crate::{LlmRules, ModelFactsMap, PolicyFile};

pub(super) const LLM: Option<LlmRules> = Some(LlmRules {
    min_label_mass: 0.8,
});

/// `text` with its one `from` replaced by `to`.
#[track_caller]
pub(super) fn replace(text: &str, from: &str, to: &str) -> String {
    assert_eq!(text.matches(from).count(), 1, "{from:?} in the policy");
    text.replace(from, to)
}

/// The example's models, where `toxicity` keeps every label: the example policy
/// has no warning with them.
pub(super) fn uncut_facts() -> ModelFactsMap {
    facts_with("toxicity", |toxicity| toxicity.max_kept = None)
}

/// The warnings of `text`, which must have no errors.
#[track_caller]
pub(super) fn warnings_with(
    text: &str, facts: &ModelFactsMap, plans: &BTreeMap<String, Plan>, llm: Option<LlmRules>,
) -> Vec<String> {
    let file: PolicyFile = text.parse().unwrap();
    file.compile(facts, llm).unwrap();
    let warnings = file.warnings(facts, plans, llm);
    for warning in &warnings {
        // A key without a place would be sorted wrong.
        let parts = warning.key.split(['.', '[']).count();
        assert_eq!(warning.place().len(), parts, "{}", warning.key);
    }
    warnings.iter().map(ToString::to_string).collect()
}

/// For a rule judge, without configured plans.
#[track_caller]
pub(super) fn warnings(text: &str, facts: &ModelFactsMap) -> Vec<String> {
    warnings_with(text, facts, &BTreeMap::new(), None)
}
