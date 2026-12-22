use apollo_domain::judgement::{SetAbout, SetKind};
use serde::{Deserialize, Serialize};

use super::CompiledLabel;

/// Labels that are judged together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledSet {
    pub id: String,
    pub kind: SetKind,
    pub about: SetAbout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abstain: Option<CompiledAbstain>,
    pub labels: Vec<CompiledLabel>,
}

/// The option of a `single` set for when there is not enough to tell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledAbstain {
    pub id: String,
    pub definition: String,
}
