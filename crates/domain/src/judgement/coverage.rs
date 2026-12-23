use std::collections::HashSet;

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

impl Coverage {
    /// Adds what one unit lacks, and counts the unit once under each state.
    pub fn add_unread(&mut self, of_unit: Vec<Unread>) {
        let states: HashSet<ReadState> = of_unit.iter().map(|unread| unread.state).collect();
        for state in states {
            match state {
                ReadState::Fresh => {}
                ReadState::Stopped => self.stopped += 1,
                ReadState::NotChecked => self.not_checked += 1,
                ReadState::Failed => self.failed += 1,
                ReadState::Stale => self.stale += 1,
                ReadState::Missing => self.missing += 1,
            }
        }
        self.unread.extend(of_unit);
    }

    /// How many units have a result not checked, failed, stale or missing. One
    /// that was stopped is left out: what stopped it is known.
    pub fn unchecked_units(&self) -> usize {
        let unchecked = self
            .unread
            .iter()
            .filter(|unread| unread.state != ReadState::Stopped);
        let units: HashSet<&UnitRef> = unchecked.map(|unread| &unread.unit).collect();
        units.len()
    }
}

impl Unread {
    /// `None` when the result is fresh.
    pub fn new(
        unit: UnitRef, model: ModelName, from: Option<ModelName>, state: ReadState,
        stopped_by: Option<StepName>,
    ) -> Option<Self> {
        let reason = match state {
            ReadState::Fresh => return None,
            ReadState::Stopped => "an earlier step already triggered a label",
            ReadState::NotChecked if stopped_by.is_some() => "an earlier step stopped the plan",
            ReadState::NotChecked => "the content could not be checked",
            ReadState::Failed => "the classifier failed",
            ReadState::Stale => "made with other model settings",
            ReadState::Missing => "no result",
        };
        Some(Self {
            unit,
            model: Some(model),
            from,
            state,
            reason: reason.to_string(),
            stopped_by,
        })
    }

    /// Everything of a part whose source is gone, and with it what kind of
    /// media it was.
    pub fn deleted_source(unit: UnitRef) -> Self {
        Self {
            unit,
            model: None,
            from: None,
            state: ReadState::Missing,
            reason: "the source was deleted".to_string(),
            stopped_by: None,
        }
    }
}
