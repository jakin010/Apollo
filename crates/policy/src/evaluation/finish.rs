use apollo_domain::judgement::Judgement;
use apollo_domain::privacy::SecretId;

use super::evidence_reading::EvidenceReading;
use super::{Evaluation, LlmScore, LlmScores};
use crate::audit::AuditKey;
use crate::policy::CompiledLabel;

/// The last steps, from what the rules say to the judgement that is stored.
impl Evaluation<'_> {
    /// `None` for `llm` is a rule judge. `secret_id` names the secret that
    /// `audit_key` comes from.
    pub fn finish(
        mut self, llm: Option<LlmScores>, audit_key: &AuditKey, secret_id: &SecretId, task_id: &str,
    ) -> Judgement {
        let mut low_coverage = self.low_coverage();
        if let Some(scores) = &llm {
            self.add_llm_scores(scores);
            low_coverage |= scores.low_coverage;
        }
        let tier = self.tier().map(str::to_string);
        self.draw_audit(audit_key, task_id);

        let (model_revision, judge_revision) = llm
            .map(|scores| (scores.model_revision, scores.judge_revision))
            .unzip();
        Judgement {
            sets: self.sets,
            review: self.review,
            tier,
            low_coverage,
            coverage: self.coverage,
            policy_revision: self.policy.revision(),
            model_revision,
            judge_revision,
            secret_id: secret_id.clone(),
        }
    }

    /// Only labels without evidence take a score, so no label that a rule
    /// triggered changes and the tier can't fall.
    fn add_llm_scores(&mut self, scores: &LlmScores) {
        self.coverage.cut = scores.cut;
        self.coverage.withheld = scores.withheld;
        for (set, judged_set) in self.policy.sets.iter().zip(&mut self.sets) {
            for (place, judged) in judged_set.labels.iter_mut().enumerate() {
                // `None` for a single set's option to abstain.
                let label = set.labels.get(place);
                if label.is_some_and(|label| !label.evidence.is_empty()) {
                    continue;
                }
                match scores.get(&set.id, &judged.id) {
                    Some(LlmScore::Score(score)) => {
                        let threshold = label.and_then(|label| label.provisional_threshold);
                        judged.score = Some(score);
                        judged.triggered = threshold.is_some_and(|threshold| score >= threshold);
                        judged.provisional = true;
                        judged.abstained = None;
                    }
                    Some(LlmScore::Abstained(reason)) => judged.abstained = Some(reason),
                    None => {}
                }
            }
            judged_set.abstain_as_a_whole();
        }
    }

    fn draw_audit(&mut self, key: &AuditKey, task_id: &str) {
        let probabilities = self.audit_probabilities();
        let labels = self
            .sets
            .iter_mut()
            .flat_map(|set| set.labels.iter_mut().map(|label| (&set.id, label)));
        for ((set, label), probability) in labels.zip(probabilities) {
            let draw = key.draw(task_id, set, &label.id);
            label.audited = draw.is_marked(probability);
            label.audit_probability = Some(probability);
        }
    }

    /// One for each label, set after set.
    fn audit_probabilities(&self) -> Vec<f64> {
        let rates = &self.policy.audit;
        let sets = self.policy.sets.iter().zip(&self.sets);
        let labels = sets.flat_map(|(set, judged)| {
            let judged = judged.labels.iter().enumerate();
            judged.map(|(place, judged)| (set.labels.get(place), judged))
        });
        labels
            .map(|(label, judged)| {
                let banded = label.and_then(|label| {
                    let trigger = self.deciding_trigger(label)?;
                    Some(rates.of_score(judged.score?, label.review_from?, trigger))
                });
                banded.unwrap_or(rates.base_rate)
            })
            .collect()
    }

    /// The trigger of the evidence that decides `label`; `None` without a
    /// reading.
    fn deciding_trigger(&self, label: &CompiledLabel) -> Option<f32> {
        let readings = self.evidence_readings(&label.evidence, &self.units);
        Some(EvidenceReading::deciding(&readings)?.probe.trigger)
    }
}
