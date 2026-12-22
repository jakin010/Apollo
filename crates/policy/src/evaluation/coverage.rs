use std::collections::HashMap;

use apollo_domain::judgement::{Coverage, UnitRef, Unread};
use apollo_domain::model::ModelName;
use apollo_domain::plan::StepName;
use apollo_domain::subject::{PartContent, PartId, ReadState, SourceCopy, Subject};
use apollo_domain::task::{SkipReason, StepResult, StepState};

use super::{Evaluation, JudgeInput};
use crate::policy::is_blank;

/// How much of the subject was looked at.
impl Evaluation<'_> {
    /// Whether more fields and parts went unchecked than the policy allows.
    pub fn low_coverage(&self) -> bool {
        self.coverage.unchecked_units() > self.policy.max_unchecked as usize
    }

    pub(super) fn measured_coverage(&self, input: &JudgeInput<'_>) -> Coverage {
        let Subject { fields, parts, .. } = input.subject;
        let texts = fields.iter().map(|field| Some(field.text.as_str()));
        let texts = texts.chain(parts.iter().map(|part| match &part.content {
            PartContent::Text(text) => Some(text.as_str()),
            PartContent::Source(_) => None,
        }));
        let mut screens: HashMap<usize, Vec<&StepResult>> = HashMap::new();
        for screen in input.screens {
            if let Some(place) = input.place(self.policy, screen.unit) {
                screens.entry(place).or_default().push(screen);
            }
        }
        let sources = input.sources.iter();
        let copies: HashMap<&PartId, &SourceCopy> = sources
            .filter_map(|(part, copy)| Some((part, copy.as_ref()?)))
            .collect();

        let mut coverage = Coverage::default();
        for (place, (of_unit, text)) in self.units.iter().zip(texts).enumerate() {
            coverage.total += 1;
            if text.is_some_and(is_blank) {
                coverage.empty += 1;
                continue;
            }
            if !of_unit.readings.is_empty() {
                coverage.read += 1;
            }
            coverage.add_unread(match &of_unit.unit {
                UnitRef::Part(part) if text.is_none() => match copies.get(part) {
                    Some(copy) => self.unread_of_source(&of_unit.unit, copy),
                    None => vec![Unread::deleted_source(of_unit.unit.clone())],
                },
                unit => {
                    let screens = screens.get(&place).map_or(&[][..], Vec::as_slice);
                    self.unread_screens(unit, screens)
                }
            });
        }
        coverage
    }

    /// In the policy's order, like [`unread_screens`](Self::unread_screens).
    fn unread_of_source(&self, unit: &UnitRef, copy: &SourceCopy) -> Vec<Unread> {
        self.policy
            .required_results(copy)
            .filter_map(|result| {
                Unread::new(
                    unit.clone(),
                    result.model.clone(),
                    result.from.clone(),
                    result.state,
                    result.stopped_by.clone(),
                )
            })
            .collect()
    }

    /// `screens` are those of `unit`.
    fn unread_screens(&self, unit: &UnitRef, screens: &[&StepResult]) -> Vec<Unread> {
        let models = self.policy.screens.models().into_iter();
        models
            .filter_map(|model| {
                let (state, stopped_by) = self.screen_state(model, screens);
                Unread::new(unit.clone(), model.clone(), None, state, stopped_by)
            })
            .collect()
    }

    /// The state of the result of `model`, and the step that kept it from being
    /// made.
    fn screen_state(
        &self, model: &ModelName, screens: &[&StepResult],
    ) -> (ReadState, Option<StepName>) {
        let Some(screen) = screens.iter().find(|screen| &screen.model == model) else {
            return (ReadState::Missing, None);
        };
        match &screen.state {
            StepState::Done => (ReadState::Fresh, None),
            StepState::Failed => (ReadState::Failed, None),
            StepState::Skipped(SkipReason::Gated { by }) => {
                let triggered = screens.iter().any(|gate| {
                    &gate.step == by
                        && gate.value.as_ref().is_some_and(|value| {
                            self.policy.triggered_by(&gate.model, value, gate.complete)
                        })
                });
                let state = if triggered {
                    ReadState::Stopped
                } else {
                    ReadState::NotChecked
                };
                (state, Some(by.clone()))
            }
            StepState::Queued | StepState::Running | StepState::Cancelled => {
                (ReadState::Missing, None)
            }
        }
    }
}
