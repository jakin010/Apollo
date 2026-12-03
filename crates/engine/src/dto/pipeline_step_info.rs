use super::Gate;

#[derive(Debug, Clone, PartialEq)]
pub struct PipelineStepInfo {
    pub models: Vec<String>,
    /// The earlier model whose text the step classifies, instead of the
    /// item's input.
    pub input: Option<String>,
    /// The step's gate.
    pub stop_if: Option<Gate>,
}
