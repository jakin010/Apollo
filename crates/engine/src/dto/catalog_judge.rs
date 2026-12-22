use std::collections::BTreeMap;

use apollo_domain::judgement::{SetAbout, SetKind};
use apollo_domain::subject::{AttributeType, FieldName, JudgeName};
use apollo_policy::{PolicyFile, SetTable};

use crate::judge::JudgeState;

/// One judge as `Catalog.Get` shows it: what a request to it can hold and what
/// it answers with. Any caller may see it, so it holds no threshold, severity
/// or evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogJudge {
    pub name: JudgeName,
    pub state: JudgeState,
    pub fields: Vec<FieldName>,
    pub roles: Vec<String>,
    pub attributes: BTreeMap<String, AttributeType>,
    /// In the policy's order.
    pub sets: Vec<CatalogSet>,
}

/// One label set of a [`CatalogJudge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogSet {
    pub id: String,
    pub kind: SetKind,
    pub about: SetAbout,
    /// In the policy's order, without the abstain label.
    pub label_ids: Vec<String>,
    pub abstain_id: Option<String>,
}

impl CatalogJudge {
    pub(crate) fn new(name: JudgeName, state: JudgeState, policy: &PolicyFile) -> Self {
        Self {
            name,
            state,
            fields: policy.fields.clone(),
            roles: policy.roles.clone(),
            attributes: policy.attributes.clone(),
            sets: policy.sets.iter().map(CatalogSet::from).collect(),
        }
    }
}

impl From<&SetTable> for CatalogSet {
    fn from(set: &SetTable) -> Self {
        Self {
            id: set.id.clone(),
            kind: set.kind,
            about: set.about,
            label_ids: set.labels.iter().map(|label| label.id.clone()).collect(),
            abstain_id: set.abstain.as_ref().map(|abstain| abstain.id.clone()),
        }
    }
}
