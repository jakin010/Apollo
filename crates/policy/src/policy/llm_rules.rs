/// What a judge's config says of its LLM that changes how a policy scores.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LlmRules {
    /// The LLM's labels abstain when less of its answer than this is on them.
    pub min_label_mass: f32,
}
