use apollo_domain::Value;
use apollo_domain::model::ModelName;

use super::{Policy, ProbeRef};
use crate::evidence::Reading;

/// What the results of a model say.
impl Policy {
    /// The readings of `value`, a result of `model`, each with its probe's
    /// index among the model's.
    pub fn readings(
        &self, model: &ModelName, value: &Value, complete: bool,
    ) -> Vec<(u32, Reading)> {
        (0..)
            .zip(self.probes_of(model))
            .filter_map(|(index, probe)| Some((index, probe.read(value, complete)?)))
            .collect()
    }

    /// Whether `value`, a result of `model`, triggers a label of the policy or
    /// its injection rule without the help of another result.
    pub fn triggered_by(&self, model: &ModelName, value: &Value, complete: bool) -> bool {
        self.probes_that_trigger_alone()
            .filter(|probe| &probe.model == model)
            .filter_map(|probe| self.probe(probe))
            .any(|probe| {
                let reading = probe.read(value, complete);
                reading.is_some_and(|reading| probe.is_reached_by(&reading))
            })
    }

    /// All but the floors that need more than one field or part.
    fn probes_that_trigger_alone(&self) -> impl Iterator<Item = &ProbeRef> {
        let labels = self.sets.iter().flat_map(|set| &set.labels);
        let of_labels = labels.flat_map(|label| {
            let floor = label.floor.iter().filter(|floor| floor.min_count == 1);
            label.evidence.iter().chain(floor.map(|floor| &floor.probe))
        });
        let injection = self.injection.iter().map(|rule| &rule.probe);
        of_labels.chain(injection)
    }
}
