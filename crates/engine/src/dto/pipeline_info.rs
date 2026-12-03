use super::PipelineStepInfo;

/// One configured pipeline, its steps in run order.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineInfo {
    pub name: String,
    pub steps: Vec<PipelineStepInfo>,
    /// The revision of its definition (see
    /// [`revision`](apollo_inference::PipelineConfigExt::revision)): what a
    /// task that runs it now records.
    pub revision: String,
}
