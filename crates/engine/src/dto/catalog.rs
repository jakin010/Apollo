use super::{ModelInfo, PipelineInfo};

/// Everything a client can run.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    /// By name.
    pub models: Vec<ModelInfo>,
    /// By name.
    pub pipelines: Vec<PipelineInfo>,
}
