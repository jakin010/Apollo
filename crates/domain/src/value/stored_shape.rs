/// The number of the form in which stored values (`Slot`, `Value`, `Sample`,
/// `Plan` and the storage crate's `Update`) are sent to another machine as
/// JSON; both sides must have the same one. Raise it when that JSON changes,
/// or when a call between the machines changes so that an older side would
/// misread it.
pub const STORED_SHAPE: u32 = 1;

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use serde::Serialize;
    use serde::de::DeserializeOwned;

    use crate::plan::{Plan, Stage, Step, StopIf, ValueRef};
    use crate::slot::{Slot, Unit};
    use crate::value::{
        Classification, ListMatch, PerceptualHash, Prediction, Sample, Scan, Segment, TextOutput,
        TimedText, Value,
    };

    use super::STORED_SHAPE;

    /// A time a plain JSON number doesn't read back exactly.
    const AT: f64 = 1.871_317_166_666_666_6;

    // The samples are written by hand: made by the code, they would change
    // with it.
    const PART: &str = r#"{"Unit":{"unit":{"Part":3},"step":"ocr"}}"#;
    const FIELD: &str = r#"{"Unit":{"unit":{"Field":1},"step":"toxic"}}"#;
    const BARE_CLASSIFICATION: &str = r#"{"Classification":{"predictions":[]}}"#;
    const CLASSIFICATION: &str = r#"{"Classification":{"predictions":[{"label":1,"name":"nsfw","score":0.9},{"label":2,"name":"","score":1e-45}],"hashes":[{"hash":"0f","quality":87,"at":1.8713171666666666}],"list_version":3,"list_epoch":"e1","matches":[{"hash":"f0","category":7,"distance":12,"at":1.8713171666666666}],"low_quality":true}}"#;
    const SCAN: &str = r#"{"Scan":{"aggregated":{"predictions":[{"label":1,"name":"nsfw","score":0.9}]},"segments":[{"label":1,"name":"nsfw","start":1.8713171666666666,"end":2.5,"peak":0.9,"peak_at":1.8713171666666666,"samples":2,"bound_start":0.0,"bound_end":1.8713171666666666}],"samples":[{"index":4,"start":1.8713171666666666,"end":2.5,"classification":{"predictions":[]}}]}}"#;
    const STILL_TEXT: &str = r#"{"Text":{"text":"a \"b\"","language":"","parts":[]}}"#;
    const VIDEO_TEXT: &str = r#"{"Text":{"text":"a","language":"en","parts":[{"start":1.8713171666666666,"end":2.5,"text":"a"}],"blank":[0.0,1.8713171666666666]}}"#;
    const SAMPLE: &str =
        r#"{"index":4,"start":1.8713171666666666,"end":2.5,"classification":{"predictions":[]}}"#;
    const PLAN: &str = r#"{"stages":[{"steps":[{"name":"ocr","model":"ocr-v5","from":"input","stop_if":{"labels":[1,3],"threshold":0.85}}]},{"steps":[{"name":"tox","model":"toxicity","from":"ocr","stop_if":null},{"name":"speech","model":"asr","from":"input_audio","stop_if":null}]}]}"#;

    fn assert_form<T>(kind: &str, value: &T, sample: &str)
    where
        T: Debug + PartialEq + Serialize + DeserializeOwned,
    {
        let advice = format!(
            "the stored form of {kind} is no longer form {STORED_SHAPE}: \
             raise STORED_SHAPE and add the new sample"
        );
        assert_eq!(serde_json::to_string(value).unwrap(), sample, "{advice}");
        match serde_json::from_str::<T>(sample) {
            Ok(read) => assert_eq!(&read, value, "{advice}"),
            Err(e) => panic!("{advice} ({e})"),
        }
    }

    // Every field is written out, without `..`, so a new one stops the build
    // here.
    fn classification() -> Classification {
        Classification {
            predictions: vec![
                Prediction {
                    label: 1,
                    name: "nsfw".into(),
                    score: 0.9,
                },
                Prediction {
                    label: 2,
                    name: String::new(),
                    score: f32::from_bits(1),
                },
            ],
            hashes: vec![PerceptualHash {
                hash: "0f".into(),
                quality: 87,
                at: AT,
            }],
            list_version: Some(3),
            list_epoch: Some("e1".into()),
            matches: vec![ListMatch {
                hash: "f0".into(),
                category: 7,
                distance: 12,
                at: AT,
            }],
            match_hashes: Vec::new(),
            low_quality: true,
        }
    }

    fn sample() -> Sample {
        Sample {
            index: 4,
            start: AT,
            end: 2.5,
            classification: Classification::default(),
        }
    }

    fn scan() -> Scan {
        Scan {
            aggregated: Classification::new(vec![Prediction::new(1, "nsfw", 0.9)]),
            segments: vec![Segment {
                label: 1,
                name: "nsfw".into(),
                start: AT,
                end: 2.5,
                peak: 0.9,
                peak_at: AT,
                samples: 2,
                bound_start: 0.0,
                bound_end: AT,
            }],
            samples: vec![sample()],
        }
    }

    fn video_text() -> TextOutput {
        TextOutput {
            text: "a".into(),
            language: "en".into(),
            parts: vec![TimedText {
                start: AT,
                end: 2.5,
                text: "a".into(),
            }],
            blank: vec![0.0, AT],
        }
    }

    fn plan() -> Plan {
        let step = |name: &str, model: &str, from, stop_if| Step {
            name: name.parse().unwrap(),
            model: model.parse().unwrap(),
            from,
            stop_if,
        };
        let gate = StopIf {
            labels: vec![1, 3],
            threshold: 0.85,
        };
        let ocr = ValueRef::Output("ocr".parse().unwrap());
        Plan {
            stages: vec![
                Stage {
                    steps: vec![step("ocr", "ocr-v5", ValueRef::Input, Some(gate))],
                },
                Stage {
                    steps: vec![
                        step("tox", "toxicity", ocr, None),
                        step("speech", "asr", ValueRef::InputAudio, None),
                    ],
                },
            ],
        }
    }

    #[test]
    fn the_stored_form_of_each_kind_is_the_one_stored_shape_numbers() {
        for (unit, step, json) in [
            (Unit::Part(3), "ocr", PART),
            (Unit::Field(1), "toxic", FIELD),
        ] {
            let slot = Slot::Unit {
                unit,
                step: step.parse().unwrap(),
            };
            // A new kind needs a sample above.
            let kind = match &slot {
                Slot::Unit {
                    unit: Unit::Part(_),
                    ..
                } => "a part's Slot",
                Slot::Unit {
                    unit: Unit::Field(_),
                    ..
                } => "a field's Slot",
            };
            assert_form(kind, &slot, json);
        }
        for (value, json) in [
            (
                Value::Classification(Classification::default()),
                BARE_CLASSIFICATION,
            ),
            (Value::Classification(classification()), CLASSIFICATION),
            (Value::Scan(scan()), SCAN),
            (Value::Text(TextOutput::still(r#"a "b""#)), STILL_TEXT),
            (Value::Text(video_text()), VIDEO_TEXT),
        ] {
            let kind = match &value {
                Value::Classification(_) => "Value::Classification",
                Value::Scan(_) => "Value::Scan",
                Value::Text(_) => "Value::Text",
            };
            assert_form(kind, &value, json);
        }
        assert_form("Sample", &sample(), SAMPLE);
        assert_form("Plan", &plan(), PLAN);
    }
}
