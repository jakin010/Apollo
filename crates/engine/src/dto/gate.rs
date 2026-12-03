use super::Trigger;

/// A pipeline step's gate: `model`'s output reaching `trigger`.
#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    pub model: String,
    pub trigger: Trigger,
}
