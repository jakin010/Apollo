use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use super::{AbstainReason, DecidingEvidence};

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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "write_exact",
        deserialize_with = "read_exact"
    )]
    pub margin: Option<f64>,
    /// The probability the label had of being audited, whether it was or not.
    /// Stored only: no reply shows it, since it would tell where a trigger
    /// lies. `None` until the audit sample is drawn.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "write_exact",
        deserialize_with = "read_exact"
    )]
    pub audit_probability: Option<f64>,
}

/// Writes the number as text. `serde_json` reads some `f64` numbers back with
/// another last bit, and its `float_roundtrip` feature would also change how
/// every other crate of the build reads numbers, model files included.
#[expect(clippy::ref_option, reason = "serde passes a reference to the field")]
fn write_exact<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => serializer.collect_str(value),
        None => serializer.serialize_none(),
    }
}

fn read_exact<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    let text = String::deserialize(deserializer)?;
    text.parse().map(Some).map_err(de::Error::custom)
}
