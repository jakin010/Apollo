use std::fmt;

use apollo_domain::judgement::{Coverage, JudgedLabel, JudgedSet, ReviewEntry, UnitRef};
use apollo_domain::model::ModelName;

use super::JudgeInput;
use crate::evidence::Reading;
use crate::policy::{Policy, ProbeRef};

/// What a policy says of one subject, before its audit sample is drawn.
#[derive(Clone, PartialEq)]
pub struct Evaluation<'a> {
    pub policy: &'a Policy,
    /// In the policy's order.
    pub sets: Vec<JudgedSet>,
    /// The injection rule, judged like a label with evidence; `None` when the
    /// policy has none.
    pub injection: Option<JudgedLabel>,
    /// Every field and part once, the one to look at first in front.
    pub review: Vec<ReviewEntry>,
    /// `cut` and `withheld` are 0: only an LLM leaves text out.
    pub coverage: Coverage,
    /// The fields, then the parts, each in the subject's order.
    pub(super) units: Vec<UnitReadings>,
}

/// The readings of one field or part, in the policy's order of results.
#[derive(Clone, PartialEq)]
pub(super) struct UnitReadings {
    pub(super) unit: UnitRef,
    pub(super) readings: Vec<(ProbeRef, Reading)>,
}

impl<'a> Evaluation<'a> {
    pub(crate) fn new(policy: &'a Policy, input: &JudgeInput<'_>) -> Self {
        let mut evaluation = Self {
            policy,
            sets: Vec::new(),
            injection: None,
            review: Vec::new(),
            coverage: Coverage::default(),
            units: input.readings(policy),
        };
        evaluation.sets = evaluation.judged_sets();
        evaluation.injection = evaluation.judged_injection();
        evaluation.review = evaluation.review_order(input.subject);
        evaluation.coverage = evaluation.measured_coverage(input);
        evaluation
    }
}

impl UnitReadings {
    /// Each of the `readings` comes with its probe's index among `model`'s.
    pub(super) fn add(
        &mut self, model: &ModelName, readings: impl IntoIterator<Item = (u32, Reading)>,
    ) {
        let readings = readings.into_iter().map(|(index, reading)| {
            let model = model.clone();
            (ProbeRef { model, index }, reading)
        });
        self.readings.extend(readings);
    }

    /// The readings of `probe`: more than one when several models read text
    /// from the unit.
    pub(super) fn of<'a>(&'a self, probe: &'a ProbeRef) -> impl Iterator<Item = &'a Reading> {
        self.readings
            .iter()
            .filter(move |(of_probe, _)| of_probe == probe)
            .map(|(_, reading)| reading)
    }
}

// It says what the subject is thought to be, so only counts are shown.
impl fmt::Debug for Evaluation<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            policy: _,
            sets,
            injection: _,
            review: _,
            coverage: _,
            units,
        } = self;
        f.debug_struct("Evaluation")
            .field("sets", &sets.len())
            .field("units", &units.len())
            .finish_non_exhaustive()
    }
}
