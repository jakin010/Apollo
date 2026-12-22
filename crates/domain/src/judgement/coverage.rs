use serde::{Deserialize, Serialize};

use super::UnitRef;
use crate::model::ModelName;
use crate::plan::StepName;
use crate::subject::ReadState;

/// How many of the subject's fields and parts were read. A unit counts once
/// under each state one of its results has, so the counts can add up to more
/// than `total`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub total: u32,
    pub read: u32,
    pub empty: u32,
    /// Some of the unit's text was left out of what the LLM was shown.
    pub cut: u32,
    /// Kept from the LLM, because its text wasn't cleared of injection.
    pub withheld: u32,
    pub not_checked: u32,
    pub failed: u32,
    pub stale: u32,
    pub missing: u32,
    pub stopped: u32,
    pub unread: Vec<Unread>,
}

/// A result the policy needs and couldn't use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub unit: UnitRef,
    /// `None` when the part's source was deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelName>,
    /// The model whose output `model` reads; `None` when it reads the unit
    /// itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<ModelName>,
    /// Never `Fresh`.
    pub state: ReadState,
    /// A fixed phrase, never a source's error text, which can hold a URL.
    pub reason: String,
    /// The step whose gate kept the result from being made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<StepName>,
}
