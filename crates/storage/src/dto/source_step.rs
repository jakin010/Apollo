use std::collections::BTreeMap;
use std::fmt;

use apollo_domain::ErrorKind;
use apollo_domain::model::ModelName;
use apollo_domain::slot::Slot;
use apollo_domain::task::StepState;
use apollo_domain::value::Value;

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
}

impl SourceStep {
    /// How many sources one read covers.
    pub(crate) const SOURCES_PER_READ: usize = 50;

    fn new(slot: Slot, update: Update) -> Self {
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
        }
    }

    /// The steps of each source, in slot order, from the stored `results`, each
    /// beside the id of its source.
    pub(crate) fn by_source(results: Vec<(String, Slot, Update)>) -> BTreeMap<String, Vec<Self>> {
        let mut steps: BTreeMap<String, Vec<Self>> = BTreeMap::new();
        for (source, slot, update) in results {
            steps
                .entry(source)
                .or_default()
                .push(Self::new(slot, update));
        }
        for steps in steps.values_mut() {
            steps.sort_by(|a, b| a.slot.cmp(&b.slot));
        }
        steps
    }
}

// The output says what is in the caller's media: only whether there is one is
// shown.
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
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::slot::Unit;
    use apollo_domain::value::TextOutput;

    use super::*;

    #[test]
    fn debug_shows_that_there_is_an_output_and_not_which() {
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
        };
        for shown in [format!("{step:?}"), format!("{step:#?}")] {
            assert!(shown.contains("value: true"), "{shown}");
            assert!(shown.contains("Done"), "{shown}");
            for hidden in ["s3cret", "6 bytes"] {
                assert!(!shown.contains(hidden), "`{hidden}` in {shown}");
            }
        }
    }
}
