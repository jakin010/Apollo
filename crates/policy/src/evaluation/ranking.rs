use apollo_domain::judgement::{ReviewEntry, ReviewLabel};
use apollo_domain::subject::Subject;

use super::Evaluation;
use super::evaluation::UnitReadings;
use super::evidence_reading::EvidenceReading;
use super::labels::INJECTION;
use crate::evidence::Margin;
use crate::policy::{CompiledFloor, ProbeRef};

/// A label with evidence, or the injection rule.
struct Rule<'a> {
    /// `None` for the injection rule.
    set: Option<&'a str>,
    label: &'a str,
    severity: Option<u32>,
    review_from: Option<f32>,
    evidence: &'a [ProbeRef],
    /// Only a floor that enough fields and parts reach.
    hit_floor: Option<&'a CompiledFloor>,
}

/// A rule that counts on a field or part: it is triggered there, or at its
/// `review_from`.
struct Finding {
    severity: Option<u32>,
    margin: Margin,
    blocklist_hit: bool,
    floor_hit: bool,
    label: ReviewLabel,
}

/// What a field or part is ordered by, the highest first. The order of the
/// fields is that of the comparison.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    /// On a blocklist or a floor.
    hit: bool,
    /// The highest severity, and the highest margin at that severity.
    worst: Option<(Option<u32>, Margin)>,
    created_at: Option<i64>,
}

/// The order to review the fields and parts in.
impl Evaluation<'_> {
    pub(super) fn review_order(&self, subject: &Subject) -> Vec<ReviewEntry> {
        let labels = self.label_rules();
        let injection = self.injection_rule();
        let fields = subject.fields.iter().map(|_| None);
        let times = fields.chain(subject.parts.iter().map(|part| part.created_at));

        let mut entries: Vec<(Rank, ReviewEntry)> = self
            .units
            .iter()
            .zip(times)
            .map(|(unit, created_at)| {
                let labels = labels.iter().filter_map(|rule| self.finding(rule, unit));
                let injection = injection.as_ref();
                let injection = injection.and_then(|rule| self.finding(rule, unit));
                Self::entry(unit, created_at, labels.collect(), injection)
            })
            .collect();
        // Stable, so that equal ones keep the request's order.
        entries.sort_by(|(a, _), (b, _)| b.cmp(a));
        entries.into_iter().map(|(_, entry)| entry).collect()
    }

    fn entry(
        unit: &UnitReadings, created_at: Option<i64>, labels: Vec<Finding>,
        injection: Option<Finding>,
    ) -> (Rank, ReviewEntry) {
        let findings = || labels.iter().chain(&injection);
        let blocklist_hit = findings().any(|finding| finding.blocklist_hit);
        let floor_hit = findings().any(|finding| finding.floor_hit);
        let worst = findings()
            .map(|finding| (finding.severity, finding.margin))
            .max();
        let rank = Rank {
            hit: blocklist_hit || floor_hit,
            worst,
            created_at,
        };

        let mut labels: Vec<ReviewLabel> =
            labels.into_iter().map(|finding| finding.label).collect();
        // Stable, so that equal ones keep the policy's order.
        labels.sort_by(|a, b| b.score.total_cmp(&a.score));
        let entry = ReviewEntry {
            unit: unit.unit.clone(),
            ranked: worst.is_some(),
            blocklist_hit,
            floor_hit,
            labels,
            injection: injection.map(|finding| finding.label),
        };
        (rank, entry)
    }

    /// `None` when `rule` doesn't count on `unit`.
    fn finding(&self, rule: &Rule<'_>, unit: &UnitReadings) -> Option<Finding> {
        let readings = self.evidence_readings(rule.evidence, std::slice::from_ref(unit));
        let shown = EvidenceReading::deciding(&readings)?;
        let floor = rule
            .hit_floor
            .and_then(|floor| self.floor_reading(floor, unit));
        let triggered = floor.is_some() || readings.iter().any(EvidenceReading::is_triggered);
        let for_review = rule.review_from.is_some_and(|review_from| {
            let mut scores = readings.iter().map(|evidence| evidence.reading.score);
            scores.any(|score| score >= review_from)
        });
        if !triggered && !for_review {
            return None;
        }

        // A floor may lie below every level at which the evidence notes a place.
        let place = Some(shown.reading)
            .filter(|reading| reading.start.is_some())
            .or(floor);
        Some(Finding {
            severity: rule.severity,
            margin: shown.margin,
            blocklist_hit: readings
                .iter()
                .any(|evidence| evidence.probe.blocklist && evidence.is_triggered()),
            floor_hit: floor.is_some(),
            label: ReviewLabel {
                set: rule.set.map(str::to_string),
                label: rule.label.to_string(),
                score: shown.reading.score,
                triggered,
                partial: shown.reading.partial,
                start: place.and_then(|reading| reading.start),
                end: place.and_then(|reading| reading.end),
            },
        })
    }

    /// In the policy's order.
    fn label_rules(&self) -> Vec<Rule<'_>> {
        let sets = self.policy.sets.iter();
        let labels = sets.flat_map(|set| set.labels.iter().map(move |label| (set, label)));
        labels
            .filter(|(_, label)| !label.evidence.is_empty())
            .map(|(set, label)| Rule {
                set: Some(&set.id),
                label: &label.id,
                severity: label.severity,
                review_from: label.review_from,
                evidence: &label.evidence,
                hit_floor: label
                    .floor
                    .as_ref()
                    .filter(|floor| !self.floor_hits(floor).is_empty()),
            })
            .collect()
    }

    fn injection_rule(&self) -> Option<Rule<'_>> {
        let rule = self.policy.injection.as_ref()?;
        Some(Rule {
            set: None,
            label: INJECTION,
            severity: Some(rule.severity),
            review_from: Some(rule.review_from),
            evidence: std::slice::from_ref(&rule.probe),
            hit_floor: None,
        })
    }
}
