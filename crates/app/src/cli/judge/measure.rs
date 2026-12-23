use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use apollo_domain::judgement::SetKind;
use apollo_policy::PolicyFile;

use super::dto::SubjectLine;
use super::{LabelMeasure, TryReport};

/// How the judgements compare with the answers the subjects file expects.
/// Shows nothing when it expects none.
pub(super) struct Measure {
    /// By the line of the subject, then by set. Only lines that expect
    /// something.
    expected: BTreeMap<usize, BTreeMap<String, BTreeSet<String>>>,
    subjects: usize,
    judged: usize,
    failed: usize,
    /// In the policy's order.
    sets: Vec<SetMeasure>,
}

struct SetMeasure {
    id: String,
    kind: SetKind,
    /// As a judgement has them: a single set's abstain label comes last.
    labels: Vec<LabelMeasure>,
}

impl Measure {
    pub(super) fn new(policy: &PolicyFile, subjects: &[SubjectLine]) -> Self {
        let expected = subjects
            .iter()
            .filter(|subject| !subject.expected.is_empty())
            .map(|subject| (subject.number, subject.expected.clone()));
        let sets = policy.sets.iter().map(|set| {
            let labels = set.labels.iter();
            let labels =
                labels.map(|label| LabelMeasure::new(label.id.clone(), label.floor.is_some()));
            let abstain = set.abstain.iter();
            let abstain = abstain.map(|abstain| LabelMeasure::new(abstain.id.clone(), false));
            SetMeasure {
                id: set.id.clone(),
                kind: set.kind,
                labels: labels.chain(abstain).collect(),
            }
        });
        Self {
            expected: expected.collect(),
            subjects: subjects.len(),
            judged: 0,
            failed: 0,
            sets: sets.collect(),
        }
    }

    /// Adds what came of one subject, if its line expects something.
    pub(super) fn add(&mut self, report: &TryReport) {
        let Some(expected) = self.expected.get(&report.line) else {
            return;
        };
        let Ok(judgement) = &report.outcome else {
            self.failed += 1;
            return;
        };
        self.judged += 1;
        for set in &mut self.sets {
            let Some(expected) = expected.get(&set.id) else {
                continue;
            };
            let Some(judged) = judgement.sets.iter().find(|judged| judged.id == set.id) else {
                continue;
            };
            for measure in &mut set.labels {
                if let Some(label) = judged.labels.iter().find(|label| label.id == measure.id) {
                    let is_expected = expected.contains(&label.id);
                    measure.add(report.line, label, judged.abstained, is_expected);
                }
            }
        }
    }
}

impl SetMeasure {
    /// Why no label of a single set has a score, when it is the same for all.
    fn unscored(&self) -> Option<String> {
        let first = self.labels.first()?.unscored()?;
        let is_shared = |label: &LabelMeasure| label.unscored().as_ref() == Some(&first);
        (self.kind == SetKind::Single && self.labels.iter().all(is_shared)).then_some(first)
    }
}

impl fmt::Display for Measure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.expected.is_empty() {
            return Ok(());
        }
        writeln!(
            f,
            "\nexpected answers: {} of {} subjects measured, {} not judged, {} without expected \
             answers",
            self.judged,
            self.subjects,
            self.failed,
            self.subjects - self.expected.len()
        )?;
        for set in &self.sets {
            // No judged subject has answers for it.
            if set.labels.iter().all(LabelMeasure::is_empty) {
                continue;
            }
            if let Some(why) = set.unscored() {
                writeln!(f, "  set `{}`: {why}", set.id)?;
                continue;
            }
            writeln!(f, "  set `{}`:", set.id)?;
            set.labels.iter().try_for_each(|label| label.fmt(f))?;
        }
        Ok(())
    }
}
