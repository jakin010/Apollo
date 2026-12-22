use apollo_domain::judgement::{AbstainReason, DecidingEvidence, JudgedLabel, JudgedSet, SetKind};

use super::Evaluation;
use super::evaluation::UnitReadings;
use super::evidence_reading::EvidenceReading;
use crate::policy::{CompiledFloor, CompiledLabel, CompiledSet, ProbeRef};

/// What the injection rule is called where a label is named.
pub(super) const INJECTION: &str = "injection";

/// The labels of the policy, each with the evidence that decides it.
impl Evaluation<'_> {
    pub(super) fn judged_sets(&self) -> Vec<JudgedSet> {
        self.policy
            .sets
            .iter()
            .map(|set| self.judged_set(set))
            .collect()
    }

    pub(super) fn judged_injection(&self) -> Option<JudgedLabel> {
        let rule = self.policy.injection.as_ref()?;
        Some(self.judged_by_evidence(INJECTION, std::slice::from_ref(&rule.probe), None))
    }

    fn judged_set(&self, set: &CompiledSet) -> JudgedSet {
        let (labels, abstained) = match set.kind {
            SetKind::Multi => {
                let labels = set.labels.iter().map(|label| self.judged_label(label));
                (labels.collect(), None)
            }
            // Which one label fits is for an LLM to say.
            SetKind::Single => {
                let reason = AbstainReason::NeedsModel;
                let ids = set.labels.iter().map(|label| &label.id);
                let labels = ids
                    .chain(set.abstain.iter().map(|abstain| &abstain.id))
                    .map(|id| JudgedLabel::abstained(id.clone(), reason));
                (labels.collect(), Some(reason))
            }
        };
        JudgedSet {
            id: set.id.clone(),
            kind: set.kind,
            about: set.about,
            labels,
            abstained,
        }
    }

    fn judged_label(&self, label: &CompiledLabel) -> JudgedLabel {
        if label.evidence.is_empty() {
            JudgedLabel::abstained(label.id.clone(), AbstainReason::NeedsModel)
        } else {
            self.judged_by_evidence(&label.id, &label.evidence, label.floor.as_ref())
        }
    }

    fn judged_by_evidence(
        &self, id: &str, evidence: &[ProbeRef], floor: Option<&CompiledFloor>,
    ) -> JudgedLabel {
        let readings = self.evidence_readings(evidence, &self.units);
        let Some(deciding) = EvidenceReading::deciding(&readings) else {
            return JudgedLabel::abstained(id.to_string(), AbstainReason::NoSignal);
        };
        let floor_hit = floor.is_some_and(|floor| !self.floor_hits(floor).is_empty());
        let triggered = floor_hit || readings.iter().any(EvidenceReading::is_triggered);
        JudgedLabel {
            id: id.to_string(),
            score: Some(deciding.reading.score),
            triggered,
            provisional: false,
            abstained: None,
            floor_hit,
            partial: !triggered && readings.iter().any(|evidence| evidence.reading.partial),
            evidence: Some(DecidingEvidence {
                unit: deciding.unit.unit.clone(),
                model: deciding.source.model.clone(),
                label: deciding.probe.label.name.clone(),
                partial: deciding.reading.partial,
            }),
            audited: false,
            margin: Some(deciding.margin.value()),
            audit_probability: None,
        }
    }

    /// What `evidence` says on `units`, in the order that settles ties: the
    /// policy's evidence, then the units.
    pub(super) fn evidence_readings<'a>(
        &'a self, evidence: &'a [ProbeRef], units: &'a [UnitReadings],
    ) -> Vec<EvidenceReading<'a>> {
        let probes = evidence
            .iter()
            .filter_map(|source| Some((source, self.policy.probe(source)?)));
        probes
            .flat_map(|(source, probe)| {
                units.iter().flat_map(move |unit| {
                    unit.of(source).map(move |reading| EvidenceReading {
                        unit,
                        source,
                        probe,
                        reading,
                        margin: probe.margin(reading),
                    })
                })
            })
            .collect()
    }
}
