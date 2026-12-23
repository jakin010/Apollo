use std::fmt;

use apollo_domain::judgement::{AbstainReason, JudgedLabel};

use super::TryReport;
use crate::cli::curve::{Curve, Point};
use crate::ext::AbstainReasonExt;

/// How one label's judgements compare with the expected answers. A subject for
/// which the label has no score is left out of the figures.
pub(super) struct LabelMeasure {
    pub(super) id: String,
    has_floor: bool,
    /// The score and whether the label was expected.
    scored: Vec<(f32, bool)>,
    /// The same subjects, with 1 for triggered and 0 for not.
    triggered: Vec<(f32, bool)>,
    /// Why each subject left out was.
    left_out: Vec<&'static str>,
    /// The lines of the subjects that should have hit the floor and didn't.
    floor_missed: Vec<usize>,
}

impl LabelMeasure {
    pub(super) fn new(id: String, has_floor: bool) -> Self {
        Self {
            id,
            has_floor,
            scored: Vec::new(),
            triggered: Vec::new(),
            left_out: Vec::new(),
            floor_missed: Vec::new(),
        }
    }

    /// Adds the subject on `line`. `set_abstained` is why the label's whole set
    /// did.
    pub(super) fn add(
        &mut self, line: usize, label: &JudgedLabel, set_abstained: Option<AbstainReason>,
        expected: bool,
    ) {
        match (set_abstained.or(label.abstained), label.score) {
            (None, Some(score)) => {
                let triggered = if label.triggered { 1.0 } else { 0.0 };
                self.scored.push((score, expected));
                self.triggered.push((triggered, expected));
            }
            (Some(reason), _) => self.left_out.push(reason.words()),
            (None, None) => self.left_out.push(TryReport::NO_SCORE),
        }
        if self.has_floor && expected && !label.floor_hit {
            self.floor_missed.push(line);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.scored.is_empty() && self.left_out.is_empty()
    }

    /// Why no subject has a score, each reason once, and how many there are.
    /// `None` when one has.
    pub(super) fn unscored(&self) -> Option<String> {
        self.scored
            .is_empty()
            .then(|| format!("{} ({} left out)", self.reasons(), self.left_out.len()))
    }

    fn reasons(&self) -> String {
        let mut reasons: Vec<&str> = Vec::new();
        for reason in &self.left_out {
            if !reasons.contains(reason) {
                reasons.push(reason);
            }
        }
        reasons.join(", ")
    }

    /// The counts and rates when a label counts as predicted once triggered.
    pub(super) fn at_the_policy(&self) -> Option<Point> {
        Curve::new(&self.triggered, &[1.0]).0.pop()
    }

    pub(super) fn curve(&self) -> Curve {
        Curve::new(&self.scored, &Curve::twentieths())
    }
}

impl fmt::Display for LabelMeasure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(why) = self.unscored() {
            writeln!(f, "    `{}`: {why}", self.id)?;
        } else {
            write!(f, "    `{}`: {} measured", self.id, self.scored.len())?;
            if !self.left_out.is_empty() {
                write!(f, ", {} left out ({})", self.left_out.len(), self.reasons())?;
            }
            writeln!(f)?;
            if let Some(point) = self.at_the_policy() {
                writeln!(
                    f,
                    "      at the policy's thresholds: precision {}, recall {}, \
                     TP / FP / FN {} / {} / {}",
                    Point::ratio(point.precision),
                    Point::ratio(point.recall),
                    point.tp,
                    point.fp,
                    point.fn_
                )?;
            }
            writeln!(f, "      {}", Point::TABLE_HEAD)?;
            for point in &self.curve().0 {
                writeln!(f, "      {point}")?;
            }
        }
        if !self.floor_missed.is_empty() {
            let lines = self.floor_missed.iter().map(|line| format!("line {line}"));
            let lines: Vec<String> = lines.collect();
            writeln!(f, "      floor missed: {}", lines.join(", "))?;
        }
        Ok(())
    }
}
