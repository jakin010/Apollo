use serde::Deserialize;

/// `[audit]`: the share of judgements drawn for a person to check.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuditTable {
    /// The rate of a band that `rates` leaves out.
    pub base_rate: f64,
    pub rates: AuditRatesTable,
}

/// The rate of each band.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditRatesTable {
    pub below_review: Option<f64>,
    pub review: Option<f64>,
    pub triggered: Option<f64>,
    pub high: Option<f64>,
}
