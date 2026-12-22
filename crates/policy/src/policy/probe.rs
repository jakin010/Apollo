use apollo_domain::model::ModelName;
use apollo_domain::{Confirm, Label};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::exact;

/// One label of a model, with the trigger and the confirmation rule the policy
/// reads it with. Evidence, a floor and the injection rule each use one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    pub label: Label,
    /// For a floor, its lowest score.
    pub trigger: f32,
    /// Where a run of a video's samples starts to count when none reaches the
    /// trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_from: Option<f32>,
    /// The confirmation rule of the model's video strategy.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "ExactConfirm::write",
        deserialize_with = "ExactConfirm::read"
    )]
    pub confirm: Option<Confirm>,
    /// The score says how close the input is to an entry of a blocklist.
    pub blocklist: bool,
    /// The model reads text, not images.
    pub reads_text: bool,
}

/// Where a [`Policy`](super::Policy) holds a probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeRef {
    pub model: ModelName,
    /// The probe's place among the model's; stored readings use it too.
    pub index: u32,
}

/// The probes of one model, each once, in the policy's order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ModelProbes {
    pub(crate) model: ModelName,
    pub(crate) probes: Vec<Probe>,
}

/// The stored form of a [`Confirm`], which reads back equal.
#[derive(Serialize, Deserialize)]
struct ExactConfirm {
    frames: u32,
    #[serde(with = "exact")]
    window: f64,
}

impl ExactConfirm {
    #[expect(clippy::ref_option, reason = "serde passes a reference to the field")]
    fn write<S: Serializer>(rule: &Option<Confirm>, serializer: S) -> Result<S::Ok, S::Error> {
        rule.map(Self::from).serialize(serializer)
    }

    fn read<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Confirm>, D::Error> {
        let rule = Option::<Self>::deserialize(deserializer)?;
        Ok(rule.map(|Self { frames, window }| Confirm { frames, window }))
    }
}

impl From<Confirm> for ExactConfirm {
    fn from(Confirm { frames, window }: Confirm) -> Self {
        Self { frames, window }
    }
}
