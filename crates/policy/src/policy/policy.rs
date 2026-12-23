use apollo_domain::model::ModelName;
use apollo_domain::subject::{AttributeType, CopiedResult, FieldName, SourceCopy};
use apollo_domain::{ExactF64, Label, MediaKind, Plan};
use serde::{Deserialize, Serialize};

use super::{CompiledSet, ModelProbes, Probe, ProbeRef, RequiredResult};
use crate::evaluation::{Evaluation, JudgeInput};
use crate::file::{AuditTable, OnMissing};

const REVISION_PREFIX: &[u8] = b"apollo policy 1\0";

/// A policy in the form a task pins: it needs neither its file nor the config.
///
/// Holds no maps, so it serializes to the same bytes every time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    // First, so that another format is refused before its other keys are read.
    pub(crate) format: PolicyFormat,
    pub fields: Vec<FieldName>,
    pub roles: Vec<String>,
    /// By name.
    pub attributes: Vec<CompiledAttribute>,
    pub on_missing: OnMissing,
    /// How many fields and ranked parts an LLM's prompt may leave out.
    pub max_cut: u32,
    /// How many fields and parts may have a result not checked, stale, missing
    /// or failed.
    pub max_unchecked: u32,
    /// What runs over every field and text part. Each step is named after its
    /// model.
    pub screens: Plan,
    /// What an image source must have; `None` refuses such a source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Vec<RequiredResult>>,
    /// What a video source must have; `None` refuses such a source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<Vec<RequiredResult>>,
    pub(crate) probes: Vec<ModelProbes>,
    /// The labels of the `stop_if`s in `screens`, which hold only their ids.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) stop_labels: Vec<StopLabels>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection: Option<CompiledInjection>,
    pub tiers: Vec<CompiledTier>,
    pub audit: AuditRates,
    pub sets: Vec<CompiledSet>,
    /// `None` for a rule judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_label_mass: Option<f32>,
}

/// The labels one model's `stop_if` stops on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StopLabels {
    pub(crate) model: ModelName,
    pub(crate) labels: Vec<Label>,
}

/// An attribute a request may have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledAttribute {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: AttributeType,
}

/// Finds text written to steer a model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledInjection {
    pub probe: ProbeRef,
    pub severity: u32,
    pub review_from: f32,
}

/// A name for the subjects at or above a severity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledTier {
    pub name: String,
    pub min_severity: u32,
}

/// The share of judged labels drawn for a person to check, by the band of
/// their score.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AuditRates {
    /// For a label without a band.
    #[serde(with = "ExactF64")]
    pub base_rate: f64,
    #[serde(with = "ExactF64")]
    pub below_review: f64,
    #[serde(with = "ExactF64")]
    pub review: f64,
    #[serde(with = "ExactF64")]
    pub triggered: f64,
    #[serde(with = "ExactF64")]
    pub high: f64,
}

impl AuditRates {
    /// Where the highest band starts, unless the trigger lies above it.
    const HIGH_FROM: f32 = 0.95;

    /// The rate of the band `score` is in. Each band includes its lower edge;
    /// `review_from` is below `trigger`.
    pub(crate) fn of_score(&self, score: f32, review_from: f32, trigger: f32) -> f64 {
        if score >= trigger.max(Self::HIGH_FROM) {
            self.high
        } else if score >= trigger {
            self.triggered
        } else if score >= review_from {
            self.review
        } else {
            self.below_review
        }
    }
}

impl From<AuditTable> for AuditRates {
    fn from(AuditTable { base_rate, rates }: AuditTable) -> Self {
        Self {
            base_rate,
            below_review: rates.below_review.unwrap_or(base_rate),
            review: rates.review.unwrap_or(base_rate),
            triggered: rates.triggered.unwrap_or(base_rate),
            high: rates.high.unwrap_or(base_rate),
        }
    }
}

/// The one format of a stored policy this version reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub(crate) struct PolicyFormat;

impl Policy {
    /// The probes of `model`; empty when the policy reads none of its labels.
    pub fn probes_of(&self, model: &ModelName) -> &[Probe] {
        self.probes
            .iter()
            .find(|of_model| &of_model.model == model)
            .map_or(&[], |of_model| &of_model.probes)
    }

    pub fn probe(&self, probe: &ProbeRef) -> Option<&Probe> {
        self.probes_of(&probe.model).get(probe.index as usize)
    }

    /// The results a source of this kind must have; `None` when the policy
    /// takes no such source.
    pub fn required(&self, kind: MediaKind) -> Option<&[RequiredResult]> {
        match kind {
            MediaKind::Image => self.image.as_deref(),
            MediaKind::Video => self.video.as_deref(),
            MediaKind::Audio | MediaKind::Text => None,
        }
    }

    /// The results in `copy` that the policy requires, in the policy's order.
    pub(crate) fn required_results<'a>(
        &'a self, copy: &'a SourceCopy,
    ) -> impl Iterator<Item = &'a CopiedResult> {
        let required = self.required(copy.kind).unwrap_or_default();
        required.iter().flat_map(|needed| {
            let results = copy.results.iter();
            results.filter(|result| result.model == needed.model && result.from == needed.from)
        })
    }

    /// The results in `copy` that can give a label evidence: the required ones,
    /// in the policy's order, then those that stopped one of them.
    pub(crate) fn evidence_results<'a>(
        &'a self, copy: &'a SourceCopy,
    ) -> impl Iterator<Item = &'a CopiedResult> {
        let required = self.required(copy.kind).unwrap_or_default();
        let is_required = |result: &CopiedResult| {
            let mut needed = required.iter();
            needed.any(|needed| result.model == needed.model && result.from == needed.from)
        };
        let others = copy.results.iter();
        let others = others.filter(move |result| !is_required(result));
        self.required_results(copy).chain(others)
    }

    /// Every model the policy uses, each once: the screens', the required ones
    /// with those they read from, and the probes'.
    pub fn models(&self) -> Vec<&ModelName> {
        let mut models = self.screens.models();
        let required = [&self.image, &self.video]
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|result| std::iter::once(&result.model).chain(&result.from));
        for model in required.chain(self.probes.iter().map(|of_model| &of_model.model)) {
            if !models.contains(&model) {
                models.push(model);
            }
        }
        models
    }

    /// Judges `input` by its stored results alone.
    pub fn evaluate(&self, input: &JudgeInput<'_>) -> Evaluation<'_> {
        Evaluation::new(self, input)
    }

    /// The bytes a task's revision holds.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a policy holds only lists, text and numbers")
    }

    /// Reads what [`to_json`](Self::to_json) wrote.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// The hash the policy is stored under. The prefix keeps it apart from a
    /// plan's.
    pub fn revision(&self) -> String {
        blake3::Hasher::new()
            .update(REVISION_PREFIX)
            .update(self.to_json().as_bytes())
            .finalize()
            .to_hex()
            .to_string()
    }
}

impl PolicyFormat {
    const NUMBER: u32 = 1;
}

impl TryFrom<u32> for PolicyFormat {
    type Error = String;

    fn try_from(format: u32) -> Result<Self, String> {
        if format == Self::NUMBER {
            Ok(Self)
        } else {
            Err(format!(
                "policy format {format} is unknown; this version reads format {}",
                Self::NUMBER
            ))
        }
    }
}

impl From<PolicyFormat> for u32 {
    fn from(_: PolicyFormat) -> Self {
        PolicyFormat::NUMBER
    }
}
