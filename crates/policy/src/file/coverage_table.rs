use serde::Deserialize;

/// `[coverage]`: how many fields and parts may go unread before the tier is
/// `low_coverage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CoverageTable {
    /// Fields and ranked parts an LLM's prompt leaves out.
    pub max_cut: u32,
    /// Fields and parts with a result not checked, stale, missing or failed.
    pub max_unchecked: u32,
}
