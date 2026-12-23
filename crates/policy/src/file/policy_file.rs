use std::collections::BTreeMap;
use std::str::FromStr;

use apollo_domain::subject::{AttributeType, FieldName};
use serde::Deserialize;

use super::{
    AuditTable, CoverageTable, InjectionTable, OnMissing, ScreensTable, SetTable, TierTable,
};
use crate::error::PolicyError;

/// A judge's policy, as its TOML file says it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyFile {
    #[serde(default)]
    pub fields: Vec<FieldName>,
    /// What a part can be, such as `avatar` or `post`.
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub on_missing: OnMissing,
    #[serde(default)]
    pub attributes: BTreeMap<String, AttributeType>,
    #[serde(default)]
    pub coverage: CoverageTable,
    #[serde(default)]
    pub screens: ScreensTable,
    pub injection: Option<InjectionTable>,
    #[serde(default)]
    pub tiers: Vec<TierTable>,
    #[serde(default)]
    pub audit: AuditTable,
    pub sets: Vec<SetTable>,
}

impl FromStr for PolicyFile {
    type Err = PolicyError;

    /// Stops at the first problem.
    fn from_str(text: &str) -> Result<Self, PolicyError> {
        toml::from_str(text).map_err(|error| PolicyError::from_toml(text, &error))
    }
}
