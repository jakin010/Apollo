use std::collections::BTreeSet;
use std::fmt;

use apollo_domain::TaskError;
use apollo_domain::model::ModelName;
use apollo_domain::slot::Slot;
use apollo_domain::task::{Basis, StepResult, StepState};
use apollo_domain::value::Value;
use serde::{Deserialize, Serialize};

use crate::error::{Result, StorageError};
use crate::ext::{SlotExt, StoredIntExt, TaskErrorExt};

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

    /// The JSON this update is sent to another machine as, in the form
    /// [`STORED_SHAPE`](apollo_domain::value::STORED_SHAPE) numbers: its
    /// columns, the empty ones as null.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.stored()?)?)
    }

    /// Reads [`Update::to_json`] back, bit for bit. A field too many or too
    /// few is an error, and so is an `error` that is no [`TaskError`] in JSON,
    /// which a database row may hold.
    pub fn from_json(json: &str) -> Result<Self> {
        let stored: StoredUpdate = serde_json::from_str(json).map_err(StoredUpdate::refused)?;
        if let Some(error) = &stored.error
            && serde_json::from_str::<TaskError>(error).is_err()
        {
            return Err(StorageError::Corrupt(
                "an update in JSON: field `error` can't be read".into(),
            ));
        }
        stored.try_into()
    }

    /// The slots that `updates`, stored in this order, finish as done, failed
    /// or skipped, each as its columns. A slot keeps its first finish, so one
    /// that is cancelled first isn't among them. Whether a slot had finished
    /// before only the database knows.
    pub(crate) fn finished_slots(updates: &[(Slot, Self)]) -> Vec<(String, String)> {
        let mut finished = BTreeSet::new();
        updates
            .iter()
            .filter(|(slot, update)| {
                update.state.is_finished()
                    && finished.insert(slot)
                    && update.state != StepState::Cancelled
            })
            .map(|(slot, _)| slot.columns())
            .collect()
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
///
/// `Option::deserialize` makes a missing field an error, where serde would
/// read `None`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredUpdate {
    pub(crate) model: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) from_model: Option<String>,
    pub(crate) state: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) skip_reason: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) error: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) output_json: Option<String>,
    pub(crate) triggered: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) content_hash: Option<String>,
    pub(crate) low_quality: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) mr1: Option<String>,
    pub(crate) complete: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) basis: Option<String>,
    pub(crate) retries: i64,
}

impl StoredUpdate {
    /// Why a JSON text is no update. Only serde's messages about a field's name
    /// are passed on: the others can quote its value.
    fn refused(error: serde_json::Error) -> StorageError {
        let message = error.to_string();
        let names_a_field = ["missing field `", "unknown field `", "duplicate field `"]
            .iter()
            .any(|start| message.starts_with(start));
        if names_a_field {
            StorageError::Corrupt(format!("an update in JSON: {message}"))
        } else {
            error.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::ErrorKind;
    use apollo_domain::plan::ValueRef;
    use apollo_domain::slot::Unit;
    use apollo_domain::task::SkipReason;
    use apollo_domain::value::{
        Classification, Prediction, STORED_SHAPE, Sample, Scan, Segment, TextOutput,
    };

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

    /// A time a plain JSON number doesn't read back exactly.
    const AT: f64 = 1.871_317_166_666_666_6;

    fn values() -> [Value; 3] {
        let class = Classification::new(vec![Prediction::new(1, "nsfw", 0.9)]);
        let scan = Scan {
            aggregated: class.clone(),
            segments: vec![Segment {
                label: 1,
                name: "nsfw".into(),
                start: AT,
                end: AT,
                peak: 0.9,
                peak_at: AT,
                samples: 1,
                bound_start: 0.0,
                bound_end: 2.5,
            }],
            samples: vec![Sample::frame(0, AT, class.clone())],
        };
        [
            Value::Classification(class),
            Value::Scan(scan),
            Value::Text(TextOutput::from_frames([(0.0, ""), (AT, "a \"b\"\n")])),
        ]
    }

    #[test]
    fn an_update_of_each_kind_and_state_survives_json() {
        let states = [
            StepState::Queued,
            StepState::Running,
            StepState::Done,
            StepState::Failed,
            StepState::Skipped(SkipReason::Gated {
                by: "nsfw".parse().unwrap(),
            }),
            StepState::Cancelled,
        ];
        for state in states {
            for value in values().map(Some).into_iter().chain([None]) {
                let full = Update {
                    error: Some(TaskError::inference("the \"model\" failed")),
                    ..update(state.clone(), value.clone())
                };
                let bare = Update {
                    from_model: None,
                    triggered: Vec::new(),
                    content_hash: None,
                    low_quality: false,
                    mr1: None,
                    complete: false,
                    basis: None,
                    retries: 0,
                    ..update(state.clone(), value)
                };
                for original in [full, bare] {
                    let json = original.to_json().unwrap();
                    let read = Update::from_json(&json).unwrap();
                    assert_eq!(read, original, "{json}");
                    assert_eq!(read.to_json().unwrap(), json);
                }
            }
        }
    }

    #[test]
    fn the_json_of_an_update_is_the_form_stored_shape_numbers() {
        const FULL: &str = r#"{"model":"nsfw","from_model":"ocr","state":"skipped","skip_reason":"gated:nsfw","error":"{\"kind\":\"inference\",\"message\":\"m\"}","output_json":"{\"Classification\":{\"predictions\":[]}}","triggered":"[1,3]","content_hash":"ab","low_quality":true,"mr1":"mr1-x","complete":true,"basis":"dataset","retries":2}"#;
        const BARE: &str = r#"{"model":"nsfw","from_model":null,"state":"queued","skip_reason":null,"error":null,"output_json":null,"triggered":"[]","content_hash":null,"low_quality":false,"mr1":null,"complete":false,"basis":null,"retries":0}"#;
        let skipped = StepState::Skipped(SkipReason::Gated {
            by: "nsfw".parse().unwrap(),
        });
        // Every field is written out, so a new one stops the build here.
        let full = Update {
            model: "nsfw".parse().unwrap(),
            from_model: Some("ocr".parse().unwrap()),
            state: skipped,
            value: Some(Value::Classification(Classification::default())),
            triggered: vec![1, 3],
            content_hash: Some("ab".into()),
            low_quality: true,
            mr1: Some("mr1-x".into()),
            complete: true,
            basis: Some(Basis::Dataset),
            error: Some(TaskError::inference("m")),
            retries: 2,
        };
        let bare = Update {
            model: "nsfw".parse().unwrap(),
            from_model: None,
            state: StepState::Queued,
            value: None,
            triggered: Vec::new(),
            content_hash: None,
            low_quality: false,
            mr1: None,
            complete: false,
            basis: None,
            error: None,
            retries: 0,
        };
        for (update, sample) in [(full, FULL), (bare, BARE)] {
            let advice = format!(
                "the JSON of an update is no longer form {STORED_SHAPE}: \
                 raise STORED_SHAPE and add the new sample"
            );
            assert_eq!(update.to_json().unwrap(), sample, "{advice}");
            match Update::from_json(sample) {
                Ok(read) => assert_eq!(read, update, "{advice}"),
                Err(e) => panic!("{advice} ({e})"),
            }
        }
    }

    #[test]
    fn each_word_in_the_json_of_an_update_is_the_one_stored_shape_numbers() {
        // Without a wildcard, so a new variant stops the build here. Then add
        // it to the list below too, and raise STORED_SHAPE.
        let state_word = |state: &StepState| match state {
            StepState::Queued => r#""state":"queued","skip_reason":null"#,
            StepState::Running => r#""state":"running","skip_reason":null"#,
            StepState::Done => r#""state":"done","skip_reason":null"#,
            StepState::Failed => r#""state":"failed","skip_reason":null"#,
            StepState::Skipped(SkipReason::Gated { .. }) => {
                r#""state":"skipped","skip_reason":"gated:nsfw""#
            }
            StepState::Cancelled => r#""state":"cancelled","skip_reason":null"#,
        };
        let basis_word = |basis: Basis| match basis {
            Basis::Dataset => r#""basis":"dataset""#,
        };
        let kind_word = |kind: ErrorKind| match kind {
            ErrorKind::Unspecified => r#"{\"kind\":\"unspecified\","#,
            ErrorKind::Fetch => r#"{\"kind\":\"fetch\","#,
            ErrorKind::Decode => r#"{\"kind\":\"decode\","#,
            ErrorKind::Inference => r#"{\"kind\":\"inference\","#,
            ErrorKind::Timeout => r#"{\"kind\":\"timeout\","#,
            ErrorKind::Cancelled => r#"{\"kind\":\"cancelled\","#,
            ErrorKind::ModelUnavailable => r#"{\"kind\":\"model_unavailable\","#,
            ErrorKind::Internal => r#"{\"kind\":\"internal\","#,
            ErrorKind::WaitExpired => r#"{\"kind\":\"wait_expired\","#,
        };
        let skipped = StepState::Skipped(SkipReason::Gated {
            by: "nsfw".parse().unwrap(),
        });
        let states = [
            StepState::Queued,
            StepState::Running,
            StepState::Done,
            StepState::Failed,
            skipped,
            StepState::Cancelled,
        ];
        let kinds = [
            ErrorKind::Unspecified,
            ErrorKind::Fetch,
            ErrorKind::Decode,
            ErrorKind::Inference,
            ErrorKind::Timeout,
            ErrorKind::Cancelled,
            ErrorKind::ModelUnavailable,
            ErrorKind::Internal,
            ErrorKind::WaitExpired,
        ];
        let states = states.map(|state| (state_word(&state), update(state, None)));
        let kinds = kinds.map(|kind| {
            let mut failed = update(StepState::Failed, None);
            failed.error = Some(TaskError::new(kind, "m"));
            (kind_word(kind), failed)
        });
        let basis = Basis::Dataset;
        let mut based = update(StepState::Done, None);
        based.basis = Some(basis);
        for (word, update) in states
            .into_iter()
            .chain(kinds)
            .chain([(basis_word(basis), based)])
        {
            let json = update.to_json().unwrap();
            assert!(
                json.contains(word),
                "{json} has no {word}: the JSON of an update is no longer form \
                 {STORED_SHAPE}, so raise STORED_SHAPE and write the new word here"
            );
        }
    }

    #[test]
    fn an_update_in_json_of_another_shape_is_refused_without_quoting_it() {
        const SECRET: &str = "s3cret";
        let mut good = update(
            StepState::Failed,
            Some(Value::Text(TextOutput::still(SECRET))),
        );
        good.error = Some(TaskError::custom(SECRET));
        let json = good.to_json().unwrap();
        let fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&json).unwrap();
        assert_eq!(fields.len(), 13);
        let refusal = |json: &str| {
            let err = Update::from_json(json).unwrap_err();
            for shown in [err.to_string(), format!("{err:?}")] {
                assert!(!shown.contains(SECRET), "{shown}");
            }
            err
        };
        let write = |fields: &serde_json::Map<_, _>| serde_json::to_string(fields).unwrap();

        for name in fields.keys() {
            let mut fewer = fields.clone();
            fewer.remove(name);
            let err = refusal(&write(&fewer));
            assert!(
                err.to_string().contains(&format!("missing field `{name}`")),
                "{err}"
            );

            let mut wrong = fields.clone();
            wrong[name] = serde_json::json!([SECRET]);
            assert!(matches!(refusal(&write(&wrong)), StorageError::Serde(_)));
        }

        let mut more = fields.clone();
        more.insert("verdict".into(), SECRET.into());
        let err = refusal(&write(&more));
        assert!(err.to_string().contains("unknown field `verdict`"), "{err}");

        let twice = json.replacen('{', &format!(r#"{{"mr1":"{SECRET}","#), 1);
        let err = refusal(&twice);
        assert!(err.to_string().contains("duplicate field `mr1`"), "{err}");

        for unread in [
            SECRET.to_string(),
            format!(r#"{{"kind":"{SECRET}","message":"m"}}"#),
            format!(r#"{{"message":"{SECRET}"}}"#),
        ] {
            let mut other_error = fields.clone();
            other_error["error"] = unread.into();
            let err = refusal(&write(&other_error));
            assert!(matches!(err, StorageError::Corrupt(_)), "{err:?}");
            assert!(err.to_string().contains("field `error`"), "{err}");
        }

        let mut other_value = fields;
        other_value["output_json"] = format!(r#"{{"Text":{{"text":["{SECRET}"]}}}}"#).into();
        refusal(&write(&other_value));
        other_value["output_json"] = format!(r#"{{"{SECRET}":{{}}}}"#).into();
        refusal(&write(&other_value));

        refusal(&json[..json.len() - 1]);
        refusal(&format!(r#""{SECRET}""#));
        refusal("");
    }
}
