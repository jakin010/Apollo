use apollo_domain::judgement::{SetAbout, SetKind};
use serde::Deserialize;

use super::LabelTable;

/// `[[sets]]`: labels that are judged together.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetTable {
    pub id: String,
    pub kind: SetKind,
    pub about: SetAbout,
    pub abstain: Option<AbstainTable>,
    pub labels: Vec<LabelTable>,
}

/// The option of a `single` set for when there is not enough to tell.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbstainTable {
    pub id: String,
    pub definition: String,
}
