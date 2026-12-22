use serde::{Deserialize, Serialize};

use super::{AbstainReason, DecidingEvidence};
use crate::ExactF64;

/// One label of a set, as the judge decided it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgedLabel {
    pub id: String,
    /// `None` when the label abstained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    pub triggered: bool,
    /// Scored by the LLM.
    pub provisional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abstained: Option<AbstainReason>,
    pub floor_hit: bool,
    /// Not triggered, and some of its evidence is partial.
    pub partial: bool,
    /// `None` for an LLM score.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<DecidingEvidence>,
    /// In the audit sample.
    pub audited: bool,
    /// How far the deciding evidence is towards its trigger, 1 at the trigger.
    /// Stored only: no reply shows it. `None` without deciding evidence.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ExactF64")]
    pub margin: Option<f64>,
    /// The probability the label had of being audited, whether it was or not.
    /// Stored only: no reply shows it, since it would tell where a trigger
    /// lies. `None` until the audit sample is drawn.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ExactF64")]
    pub audit_probability: Option<f64>,
}

impl JudgedLabel {
    pub fn abstained(id: String, reason: AbstainReason) -> Self {
        Self {
            id,
            score: None,
            triggered: false,
            provisional: false,
            abstained: Some(reason),
            floor_hit: false,
            partial: false,
            evidence: None,
            audited: false,
            margin: None,
            audit_probability: None,
        }
    }
}
