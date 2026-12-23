use serde::Deserialize;

/// `[[tiers]]`: a name for the subjects at or above a severity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierTable {
    pub name: String,
    pub min_severity: u32,
}
