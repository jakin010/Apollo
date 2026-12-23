use apollo_domain::model::ModelName;
use apollo_domain::{Classification, Label, Prediction, Value};

use super::Policy;

/// A label a policy uses that its model no longer has under the pinned id and
/// name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangedLabel<'a> {
    pub pinned: &'a Label,
    /// The name of the pinned id now; `None` when no label has it.
    pub present: Option<&'a str>,
}

/// The labels the policy was compiled with, against those of a model now.
impl Policy {
    /// The labels of `model` that the policy reads or stops on. One used in
    /// several places comes several times.
    fn labels_of(&self, model: &ModelName) -> impl Iterator<Item = &Label> {
        let stops = self
            .stop_labels
            .iter()
            .filter(move |stop| &stop.model == model);
        let probes = self.probes_of(model).iter().map(|probe| &probe.label);
        probes.chain(stops.flat_map(|stop| &stop.labels))
    }

    pub fn uses_labels_of(&self, model: &ModelName) -> bool {
        self.labels_of(model).next().is_some()
    }

    /// The first label the policy uses of `model` that isn't in `present`, the
    /// model's labels now, with the same id and name.
    pub fn changed_label<'a>(
        &'a self, model: &ModelName, present: &'a [Label],
    ) -> Option<ChangedLabel<'a>> {
        let pinned = self
            .labels_of(model)
            .find(|pinned| !present.contains(pinned))?;
        let same_id = present.iter().find(|label| label.id == pinned.id);
        Some(ChangedLabel {
            pinned,
            present: same_id.map(|label| label.name.as_str()),
        })
    }

    /// Whether `value`, a result of `model`, was made under the labels the
    /// policy uses, as far as its predictions show. A label that is gone shows
    /// only in a text model's result that is short enough to hold every label.
    pub fn agrees_with_names_in(&self, model: &ModelName, value: &Value) -> bool {
        match value {
            Value::Classification(class) => self.agrees_with_predictions(model, class),
            Value::Scan(scan) => {
                let mut samples = scan.samples.iter();
                samples.all(|sample| self.agrees_with_predictions(model, &sample.classification))
            }
            Value::Text(_) => true,
        }
    }

    fn agrees_with_predictions(&self, model: &ModelName, class: &Classification) -> bool {
        let predictions = &class.predictions;
        // An empty result is of a blank text, which no model looked at.
        let holds_every_label =
            self.reads_text(model) && (1..Classification::TOP_COUNT).contains(&predictions.len());
        self.labels_of(model).all(|pinned| {
            let is_pinned = |p: &Prediction| p.label == pinned.id && p.name == pinned.name;
            let is_other = |p: &Prediction| (p.label == pinned.id) != (p.name == pinned.name);
            !predictions.iter().any(is_other)
                && (!holds_every_label || predictions.iter().any(is_pinned))
        })
    }

    /// Whether the policy uses labels of `model` as a text model's.
    fn reads_text(&self, model: &ModelName) -> bool {
        self.probes_of(model).iter().any(|probe| probe.reads_text)
            || self.stop_labels.iter().any(|stop| &stop.model == model)
    }
}
