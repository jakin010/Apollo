use crate::model::ModelName;

/// The plan a request asks for: a configured `[plans.<name>]`, or the given
/// models run side by side in one stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanChoice {
    Named(String),
    Models(Vec<ModelName>),
}
