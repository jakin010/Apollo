use super::Evaluation;

/// How urgent the subject is for a person to review.
impl Evaluation<'_> {
    /// The highest tier a triggered label reaches, the injection rule included.
    pub fn tier(&self) -> Option<&str> {
        let severity = self.highest_triggered_severity()?;
        let tiers = self.policy.tiers.iter();
        let reached = tiers.filter(|tier| tier.min_severity <= severity);
        let highest = reached.max_by_key(|tier| tier.min_severity)?;
        Some(&highest.name)
    }

    fn highest_triggered_severity(&self) -> Option<u32> {
        // A judged set has its labels in the policy's order; the option to
        // abstain comes after them.
        let sets = self.policy.sets.iter().zip(&self.sets);
        let labels = sets.flat_map(|(set, judged)| set.labels.iter().zip(&judged.labels));
        let of_labels = labels
            .filter(|(_, judged)| judged.triggered)
            .filter_map(|(label, _)| label.severity);
        let injection = self.policy.injection.iter().zip(&self.injection);
        let of_injection = injection
            .filter(|(_, judged)| judged.triggered)
            .map(|(rule, _)| rule.severity);
        of_labels.chain(of_injection).max()
    }
}
