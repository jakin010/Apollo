use std::collections::BTreeMap;
use std::fmt;

use apollo_domain::ErrorKind;
use apollo_domain::model::ModelName;
use apollo_domain::slot::Slot;
use apollo_domain::task::StepState;
use apollo_domain::value::{Sample, Value};

use super::Update;

/// One step of a source of a Judge task, from
/// [`TaskRefStore::source_results`](crate::store::TaskRefStore::source_results).
#[derive(Clone, PartialEq)]
pub struct SourceStep {
    pub slot: Slot,
    pub model: ModelName,
    /// The model of the step this one read from; `None` when it read the
    /// source's input.
    pub from_model: Option<ModelName>,
    /// With the reason of a skipped step.
    pub state: StepState,
    /// Only the kind: an error's message can hold a URL.
    pub error: Option<ErrorKind>,
    pub mr1: Option<String>,
    pub low_quality: bool,
    pub complete: bool,
    /// Only for the models asked for.
    pub value: Option<Value>,
    /// In sample order, each with the `mr1` it was made under. Only for the
    /// models asked for.
    pub samples: Vec<(Sample, Option<String>)>,
}

impl SourceStep {
    /// How many sources one read covers.
    pub(crate) const SOURCES_PER_READ: usize = 50;

    fn new(slot: Slot, update: Update, mut samples: Vec<(Sample, Option<String>)>) -> Self {
        samples.sort_by_key(|(sample, _)| sample.index);
        Self {
            slot,
            model: update.model,
            from_model: update.from_model,
            state: update.state,
            error: update.error.map(|error| error.kind),
            mr1: update.mr1,
            low_quality: update.low_quality,
            complete: update.complete,
            value: update.value,
            samples,
        }
    }

    /// The steps of each source, in slot order, from the stored `results` and
    /// `samples`, each beside the id of its source.
    pub(crate) fn by_source(
        results: Vec<(String, Slot, Update)>,
        samples: Vec<(String, Slot, (Sample, Option<String>))>,
    ) -> BTreeMap<String, Vec<Self>> {
        let mut samples_of: BTreeMap<(String, Slot), Vec<_>> = BTreeMap::new();
        for (source, slot, sample) in samples {
            samples_of.entry((source, slot)).or_default().push(sample);
        }
        let mut steps: BTreeMap<String, Vec<Self>> = BTreeMap::new();
        for (source, slot, update) in results {
            let key = (source, slot);
            let samples = samples_of.remove(&key).unwrap_or_default();
            let (source, slot) = key;
            let step = Self::new(slot, update, samples);
            steps.entry(source).or_default().push(step);
        }
        for steps in steps.values_mut() {
            steps.sort_by(|a, b| a.slot.cmp(&b.slot));
        }
        steps
    }
}

// The output says what is in the caller's media: only whether there is one and
// the number of samples are shown.
impl fmt::Debug for SourceStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            slot,
            model,
            from_model,
            state,
            error,
            mr1,
            low_quality,
            complete,
            value,
            samples,
        } = self;
        f.debug_struct("SourceStep")
            .field("slot", slot)
            .field("model", model)
            .field("from_model", from_model)
            .field("state", state)
            .field("error", error)
            .field("mr1", mr1)
            .field("low_quality", low_quality)
            .field("complete", complete)
            .field("value", &value.is_some())
            .field("samples", &samples.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::slot::Unit;
    use apollo_domain::value::{Classification, Prediction, TextOutput};

    use super::*;

    #[test]
    fn debug_shows_the_number_of_samples_and_no_output() {
        let step = SourceStep {
            slot: Slot::Unit {
                unit: Unit::Part(0),
                step: "ocr".parse().unwrap(),
            },
            model: "ocr".parse().unwrap(),
            from_model: None,
            state: StepState::Done,
            error: Some(ErrorKind::Fetch),
            mr1: Some("mr1-a".into()),
            low_quality: false,
            complete: true,
            value: Some(Value::Text(TextOutput::still("s3cret"))),
            samples: vec![(
                Sample {
                    index: 0,
                    start: 48.151,
                    end: 48.151,
                    classification: Classification::new(vec![Prediction::new(1, "l4bel", 0.623)]),
                },
                None,
            )],
        };
        for shown in [format!("{step:?}"), format!("{step:#?}")] {
            assert!(shown.contains("samples: 1"), "{shown}");
            assert!(shown.contains("Done"), "{shown}");
            for hidden in ["s3cret", "6 bytes", "48.151", "l4bel", "0.623"] {
                assert!(!shown.contains(hidden), "`{hidden}` in {shown}");
            }
        }
    }
}
