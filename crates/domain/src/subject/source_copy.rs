use std::fmt;

use serde::{Deserialize, Serialize};

use super::ReadState;
use crate::ExactF64;
use crate::model::ModelName;
use crate::plan::StepName;
use crate::task::MediaKind;

/// What a judge keeps of one source, so its judgement doesn't change when the
/// source does. It never holds the source's URL, upload path, metadata or
/// content hash.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceCopy {
    pub kind: MediaKind,
    /// One per (model, `from` model) the policy requires of this kind, then the
    /// others that stopped one of those on something the policy triggers on.
    pub results: Vec<CopiedResult>,
    /// The scores an LLM judge is shown; empty for a rule judge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<CopiedLabel>,
    /// The text read from the media, for an LLM judge only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<CopiedText>,
}

/// The state of one result, and what it says about the policy's
/// probes.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CopiedResult {
    pub model: ModelName,
    /// The model whose output `model` read; `None` when it read the media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<ModelName>,
    pub state: ReadState,
    /// The model revision the result was made under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mr1: Option<String>,
    /// The step whose gate kept the result from being made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<StepName>,
    /// At most one per probe, with the confirmation rule already applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub readings: Vec<CopiedReading>,
}

/// The score of one probe.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CopiedReading {
    /// The probe's index in the pinned policy's list for the model.
    pub probe: u32,
    pub score: f32,
    /// The scan stopped early, so a later sample could have scored higher.
    pub partial: bool,
    /// For a video, where the score was reached, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ExactF64")]
    pub start: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "ExactF64")]
    pub end: Option<f64>,
}

/// A score an LLM judge is shown.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CopiedLabel {
    pub model: ModelName,
    pub label: String,
    pub score: f32,
}

/// Text a model read from the media.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CopiedText {
    pub text: String,
    /// The injection probe's reading of `text`; `None` when it has no fresh
    /// result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection: Option<CopiedReading>,
}

// The copy says what is in the caller's media: no `Debug` here shows a score,
// a time or a copied text.
impl fmt::Debug for SourceCopy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            kind,
            results,
            labels,
            text,
        } = self;
        f.debug_struct("SourceCopy")
            .field("kind", kind)
            .field("results", results)
            .field("labels", &labels.len())
            .field("text", text)
            .finish()
    }
}

impl fmt::Debug for CopiedResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            model,
            from,
            state,
            mr1,
            stopped_by,
            readings,
        } = self;
        f.debug_struct("CopiedResult")
            .field("model", model)
            .field("from", from)
            .field("state", state)
            .field("mr1", mr1)
            .field("stopped_by", stopped_by)
            .field("readings", &readings.len())
            .finish()
    }
}

impl fmt::Debug for CopiedReading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            probe,
            score: _,
            partial,
            start: _,
            end: _,
        } = self;
        f.debug_struct("CopiedReading")
            .field("probe", probe)
            .field("partial", partial)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for CopiedLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            model,
            label,
            score: _,
        } = self;
        f.debug_struct("CopiedLabel")
            .field("model", model)
            .field("label", label)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for CopiedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { text, injection } = self;
        f.debug_struct("CopiedText")
            .field("text", &format_args!("{} bytes", text.len()))
            .field("injection", injection)
            .finish()
    }
}
