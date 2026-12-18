use std::fmt;

use apollo_domain::TaskError;
use apollo_domain::model::ModelName;
use apollo_domain::task::{Basis, StepResult, StepState};
use apollo_domain::value::Value;

use crate::error::{Result, StorageError};
use crate::ext::{StoredIntExt, TaskErrorExt};

/// A slot's result as [`ResultStore::write_batch`] stores it and
/// [`ResultStore::results`] reads it back: the stored part of a
/// [`StepResult`], plus the model of the step it read from. A `StepResult`'s
/// `from` comes from the task's plan revision, and its `segments` from the
/// stored samples.
///
/// [`ResultStore::write_batch`]: crate::store::ResultStore::write_batch
/// [`ResultStore::results`]: crate::store::ResultStore::results
#[derive(Clone, PartialEq)]
pub struct Update {
    pub model: ModelName,
    /// The model of the step this one read from; `None` when it read the
    /// task's input.
    pub from_model: Option<ModelName>,
    pub state: StepState,
    pub value: Option<Value>,
    pub triggered: Vec<u32>,
    pub content_hash: Option<String>,
    pub low_quality: bool,
    pub mr1: Option<String>,
    pub complete: bool,
    pub basis: Option<Basis>,
    pub error: Option<TaskError>,
    pub retries: u32,
}

impl Update {
    /// The stored part of `result`, which read from `from_model`'s step.
    pub fn new(result: &StepResult, from_model: Option<ModelName>) -> Self {
        Self {
            model: result.model.clone(),
            from_model,
            state: result.state.clone(),
            value: result.value.clone(),
            triggered: result.triggered.clone(),
            content_hash: result.content_hash.clone(),
            low_quality: result.low_quality,
            mr1: result.mr1.clone(),
            complete: result.complete,
            basis: result.basis,
            error: result.error.clone(),
            retries: result.retries,
        }
    }

    /// The `results` columns this update writes.
    pub(crate) fn stored(&self) -> Result<StoredUpdate> {
        Ok(StoredUpdate {
            model: self.model.to_string(),
            from_model: self.from_model.as_ref().map(ToString::to_string),
            state: self.state.as_str().to_string(),
            skip_reason: self.state.skip_reason().map(ToString::to_string),
            error: self.error.as_ref().map(TaskError::to_json).transpose()?,
            output_json: self.value.as_ref().map(serde_json::to_string).transpose()?,
            triggered: serde_json::to_string(&self.triggered)?,
            content_hash: self.content_hash.clone(),
            low_quality: self.low_quality,
            mr1: self.mr1.clone(),
            complete: self.complete,
            basis: self.basis.map(|b| b.as_str().to_string()),
            retries: i64::from(self.retries),
        })
    }
}

impl TryFrom<StoredUpdate> for Update {
    type Error = StorageError;

    fn try_from(stored: StoredUpdate) -> Result<Self> {
        let corrupt =
            |what: &str, e: &dyn fmt::Display| StorageError::Corrupt(format!("{what}: {e}"));
        Ok(Self {
            model: stored
                .model
                .parse()
                .map_err(|e| corrupt("the result's model", &e))?,
            from_model: stored
                .from_model
                .map(|m| m.parse())
                .transpose()
                .map_err(|e| corrupt("the result's source model", &e))?,
            state: StepState::from_tokens(&stored.state, stored.skip_reason.as_deref())
                .map_err(|e| corrupt("the result's state", &e))?,
            value: stored
                .output_json
                .map(|json| serde_json::from_str(&json))
                .transpose()?,
            triggered: serde_json::from_str(&stored.triggered)?,
            content_hash: stored.content_hash,
            low_quality: stored.low_quality,
            mr1: stored.mr1,
            complete: stored.complete,
            basis: stored
                .basis
                .map(|b| b.parse())
                .transpose()
                .map_err(|e| corrupt("the result's basis", &e))?,
            error: stored.error.map(TaskError::from_stored),
            retries: stored.retries.stored()?,
        })
    }
}

// A value can hold text a model read off the subject: only its kind is shown.
impl fmt::Debug for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = self.value.as_ref().map(|value| match value {
            Value::Classification(_) => "Classification",
            Value::Scan(_) => "Scan",
            Value::Text(_) => "Text",
        });
        f.debug_struct("Update")
            .field("model", &self.model)
            .field("from_model", &self.from_model)
            .field("state", &self.state)
            .field("value", &value)
            .field("triggered", &self.triggered)
            .field("content_hash", &self.content_hash)
            .field("low_quality", &self.low_quality)
            .field("mr1", &self.mr1)
            .field("complete", &self.complete)
            .field("basis", &self.basis)
            .field("error", &self.error)
            .field("retries", &self.retries)
            .finish()
    }
}

/// An [`Update`] as the `results` columns hold it (`triggered` is a JSON
/// array).
pub(crate) struct StoredUpdate {
    pub(crate) model: String,
    pub(crate) from_model: Option<String>,
    pub(crate) state: String,
    pub(crate) skip_reason: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) output_json: Option<String>,
    pub(crate) triggered: String,
    pub(crate) content_hash: Option<String>,
    pub(crate) low_quality: bool,
    pub(crate) mr1: Option<String>,
    pub(crate) complete: bool,
    pub(crate) basis: Option<String>,
    pub(crate) retries: i64,
}

#[cfg(test)]
mod tests {
    use apollo_domain::plan::ValueRef;
    use apollo_domain::slot::Unit;
    use apollo_domain::task::SkipReason;
    use apollo_domain::value::{Classification, Prediction, TextOutput};

    use super::*;

    fn update(state: StepState, value: Option<Value>) -> Update {
        Update {
            model: "nsfw".parse().unwrap(),
            from_model: Some("ocr".parse().unwrap()),
            state,
            value,
            triggered: vec![1, 3],
            content_hash: Some("ab".repeat(32)),
            low_quality: true,
            mr1: Some("mr1-x".into()),
            complete: true,
            basis: Some(Basis::Dataset),
            error: None,
            retries: 2,
        }
    }

    #[test]
    fn every_state_round_trips_through_the_columns() {
        let skipped = StepState::Skipped(SkipReason::Gated {
            by: "nsfw".parse().unwrap(),
        });
        let class =
            Value::Classification(Classification::new(vec![Prediction::new(1, "nsfw", 0.9)]));
        let mut failed = update(StepState::Failed, None);
        failed.error = Some(TaskError::custom("the model failed"));
        let mut bare = update(StepState::Queued, None);
        bare.from_model = None;
        bare.content_hash = None;
        bare.mr1 = None;
        bare.basis = None;
        bare.triggered = Vec::new();
        for original in [
            bare,
            update(StepState::Running, None),
            update(StepState::Done, Some(class)),
            update(StepState::Done, Some(Value::Text(TextOutput::still("hi")))),
            failed,
            update(skipped, None),
            update(StepState::Cancelled, None),
        ] {
            let stored = original.stored().unwrap();
            assert_eq!(Update::try_from(stored).unwrap(), original);
        }
    }

    #[test]
    fn a_skipped_state_keeps_its_reason_in_its_own_column() {
        let stored = update(
            StepState::Skipped(SkipReason::Gated {
                by: "nsfw".parse().unwrap(),
            }),
            None,
        )
        .stored()
        .unwrap();
        assert_eq!(stored.state, "skipped");
        assert_eq!(stored.skip_reason.as_deref(), Some("gated:nsfw"));
        assert_eq!(stored.triggered, "[1,3]");
    }

    #[test]
    fn columns_that_are_no_update_are_corrupt_data() {
        let good = || update(StepState::Done, None).stored().unwrap();
        let cases: [fn(&mut StoredUpdate); 6] = [
            |s| s.model = "not a name".into(),
            |s| s.from_model = Some(String::new()),
            |s| s.state = "finished".into(),
            |s| s.skip_reason = Some("gated:nsfw".into()),
            |s| s.basis = Some("survey".into()),
            |s| s.retries = -1,
        ];
        for spoil in cases {
            let mut stored = good();
            spoil(&mut stored);
            let err = Update::try_from(stored).unwrap_err();
            assert!(matches!(err, StorageError::Corrupt(_)), "{err:?}");
        }
        let mut stored = good();
        stored.triggered = "[1,".into();
        assert!(matches!(
            Update::try_from(stored).unwrap_err(),
            StorageError::Serde(_)
        ));
    }

    #[test]
    fn an_update_is_the_stored_part_of_a_step_result() {
        let mut result = StepResult::queued(
            Unit::Part(0),
            "tox".parse().unwrap(),
            "toxicity".parse().unwrap(),
            ValueRef::Input,
        );
        result.state = StepState::Done;
        result.value = Some(Value::Text(TextOutput::still("x")));
        result.mr1 = Some("m".into());
        result.retries = 1;
        let update = Update::new(&result, Some("ocr".parse().unwrap()));
        assert_eq!(update.model.as_str(), "toxicity");
        assert_eq!(update.from_model.unwrap().as_str(), "ocr");
        assert_eq!(update.state, StepState::Done);
        assert_eq!(update.value, result.value);
        assert_eq!(update.mr1.as_deref(), Some("m"));
        assert_eq!(update.retries, 1);
    }

    #[test]
    fn debug_shows_a_values_kind_not_its_text() {
        let shown = format!(
            "{:?}",
            update(
                StepState::Done,
                Some(Value::Text(TextOutput::still("secret words")))
            )
        );
        assert!(!shown.contains("secret words"), "{shown}");
        assert!(shown.contains("Text"), "{shown}");
    }
}
