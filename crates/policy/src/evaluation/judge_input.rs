use std::collections::HashMap;
use std::fmt;

use apollo_domain::Unit;
use apollo_domain::judgement::UnitRef;
use apollo_domain::subject::{PartId, ReadState, SourceCopy, Subject};
use apollo_domain::task::{StepResult, StepState};

use super::evaluation::UnitReadings;
use crate::policy::Policy;

/// A subject with everything that was found out about it.
#[derive(Clone, Copy)]
pub struct JudgeInput<'a> {
    pub subject: &'a Subject,
    /// The results of the policy's text screens. `Unit::Field` counts in the
    /// policy's fields, `Unit::Part` in the subject's parts.
    pub screens: &'a [StepResult],
    /// One entry per part with a source; `None` when the source was deleted.
    pub sources: &'a [(PartId, Option<SourceCopy>)],
}

impl JudgeInput<'_> {
    /// The readings of every field, then of every part, each in the subject's
    /// order. Those of one unit follow the policy's order of results, so the
    /// order of `screens` and `sources` changes nothing.
    pub(super) fn readings(&self, policy: &Policy) -> Vec<UnitReadings> {
        let Subject { fields, parts, .. } = self.subject;
        let field_units = fields
            .iter()
            .map(|field| UnitRef::Field(field.name.clone()));
        let part_units = parts.iter().map(|part| UnitRef::Part(part.id.clone()));
        let mut units: Vec<UnitReadings> = field_units
            .chain(part_units)
            .map(|unit| UnitReadings {
                unit,
                readings: Vec::new(),
            })
            .collect();

        self.add_screens(policy, &mut units);
        self.add_sources(policy, &mut units);
        units
    }

    fn add_screens(&self, policy: &Policy, units: &mut [UnitReadings]) {
        for model in policy.screens.models() {
            for screen in self.screens.iter().filter(|screen| &screen.model == model) {
                if screen.state == StepState::Done
                    && let Some(value) = &screen.value
                    && let Some(place) = self.place(policy, screen.unit)
                    && let Some(unit) = units.get_mut(place)
                {
                    let readings = policy.readings(model, value, screen.complete);
                    unit.add(model, readings);
                }
            }
        }
    }

    fn add_sources(&self, policy: &Policy, units: &mut [UnitReadings]) {
        let Subject { fields, parts, .. } = self.subject;
        let ids = parts.iter().map(|part| &part.id);
        let places: HashMap<&PartId, usize> = ids.zip(fields.len()..).collect();
        for (part, copy) in self.sources {
            let (Some(&place), Some(copy)) = (places.get(part), copy) else {
                continue;
            };
            let results = policy.required_results(copy);
            for result in results.filter(|result| result.state == ReadState::Fresh) {
                let readings = result.readings.iter();
                let readings = readings.map(|copied| (copied.probe, copied.into()));
                units[place].add(&result.model, readings);
            }
        }
    }

    /// Where a screened unit stands among the subject's fields and parts.
    pub(super) fn place(&self, policy: &Policy, unit: Unit) -> Option<usize> {
        let fields = &self.subject.fields;
        match unit {
            Unit::Field(index) => {
                let name = policy.fields.get(index as usize)?;
                fields.iter().position(|field| &field.name == name)
            }
            Unit::Part(index) => Some(fields.len() + index as usize),
        }
    }
}

// A screen's result says what is in the caller's text, so only their number is
// shown.
impl fmt::Debug for JudgeInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            subject,
            screens,
            sources,
        } = self;
        f.debug_struct("JudgeInput")
            .field("subject", subject)
            .field("screens", &screens.len())
            .field("sources", sources)
            .finish()
    }
}
