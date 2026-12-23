use apollo_domain::model::ModelName;

use super::Policy;

/// What compiling a policy without errors gives.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "made once per judge and taken apart at once"
)]
pub enum Compiled {
    Ready(Policy),
    /// The policy names labels of these models, whose labels aren't known yet.
    Waiting(Vec<ModelName>),
}
