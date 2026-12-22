use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::*;
use crate::task::MediaKind;
use crate::value::TextOutput;

const MARKER: &str = "MARKER";

fn text_part(id: &str, text: &str) -> SubjectPart {
    SubjectPart {
        id: id.parse().unwrap(),
        role: "post".into(),
        parent: None,
        created_at: None,
        content: PartContent::Text(text.into()),
    }
}

fn source_part(id: &str, task_id: &str) -> SubjectPart {
    SubjectPart {
        content: PartContent::Source(task_id.into()),
        ..text_part(id, "")
    }
}

fn field(name: &str, text: &str) -> SubjectField {
    SubjectField {
        name: name.parse().unwrap(),
        text: text.into(),
    }
}

/// Every kind of part and attribute, with `text` as each text and in each
/// attribute's name.
fn full_subject(text: &str) -> Subject {
    Subject {
        fields: vec![field("name", text), field("bio", text)],
        parts: vec![
            text_part("p2", text),
            SubjectPart {
                role: "reply".into(),
                parent: Some("p2".parse().unwrap()),
                created_at: Some(1_700_000_000),
                ..text_part("p1", text)
            },
            source_part("p3", "task-1"),
        ],
        attributes: BTreeMap::from([
            (format!("{text}-age"), AttributeValue::Integer(-987_654)),
            (format!("{text}-ratio"), AttributeValue::Number(0.8125)),
            (format!("{text}-verified"), AttributeValue::Boolean(true)),
            (format!("{text}-country"), AttributeValue::Text(text.into())),
        ]),
    }
}

fn reading() -> CopiedReading {
    CopiedReading {
        probe: 3,
        score: 0.8125,
        partial: true,
        start: Some(1.0625),
        end: Some(2.0625),
    }
}

fn rule_judge_copy() -> SourceCopy {
    SourceCopy {
        kind: MediaKind::Video,
        results: vec![
            CopiedResult {
                model: "nsfw".parse().unwrap(),
                from: None,
                state: ReadState::Fresh,
                mr1: Some("mr1-a".into()),
                stopped_by: None,
                readings: vec![
                    reading(),
                    CopiedReading {
                        probe: 4,
                        start: None,
                        end: None,
                        ..reading()
                    },
                ],
            },
            CopiedResult {
                model: "toxicity".parse().unwrap(),
                from: Some("ocr".parse().unwrap()),
                state: ReadState::Stopped,
                mr1: None,
                stopped_by: Some("gate".parse().unwrap()),
                readings: Vec::new(),
            },
        ],
        labels: Vec::new(),
        text: None,
    }
}

fn llm_judge_copy(text: &str) -> SourceCopy {
    SourceCopy {
        labels: vec![CopiedLabel {
            model: "nsfw".parse().unwrap(),
            label: "porn".into(),
            score: 0.8125,
        }],
        text: Some(CopiedText {
            text: text.into(),
            injection: Some(reading()),
        }),
        ..rule_judge_copy()
    }
}

#[track_caller]
fn assert_round_trips<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: &T) {
    let json = serde_json::to_string(value).unwrap();
    assert_eq!(&serde_json::from_str::<T>(&json).unwrap(), value, "{json}");
}

/// `value` as `{:?}` and `{:#?}`.
fn debug_forms(value: &dyn Debug) -> [String; 2] {
    [format!("{value:?}"), format!("{value:#?}")]
}

const GOOD_NAMES: [&str; 3] = ["a", "display_name", "Known-1.2_x"];
const BAD_NAMES: [&str; 5] = ["", "a b", "caf\u{e9}", "a/b", "a\n"];

#[test]
fn a_judge_name_parses_as_written_and_a_bad_one_fails_with_an_error_that_names_it() {
    for name in GOOD_NAMES.into_iter().chain([&*"n".repeat(64)]) {
        let parsed: JudgeName = name.parse().unwrap();
        assert_eq!(parsed.to_string(), name);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), json!(name));
        assert_round_trips(&parsed);
    }
    for name in BAD_NAMES.into_iter().chain([&*"n".repeat(65)]) {
        let message =
            format!("judge name `{name}` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`");
        assert_eq!(name.parse::<JudgeName>().unwrap_err().to_string(), message);
        let err = serde_json::from_value::<JudgeName>(json!(name)).unwrap_err();
        assert_eq!(err.to_string(), message);
    }
}

#[test]
fn a_field_name_parses_as_written_and_a_bad_one_fails_with_an_error_that_names_it() {
    for name in GOOD_NAMES.into_iter().chain([&*"n".repeat(64)]) {
        let parsed: FieldName = name.parse().unwrap();
        assert_eq!(parsed.to_string(), name);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), json!(name));
        assert_round_trips(&parsed);
    }
    for name in BAD_NAMES.into_iter().chain([&*"n".repeat(65)]) {
        let message =
            format!("field name `{name}` is invalid: use 1 to 64 letters, digits, `.`, `_` or `-`");
        assert_eq!(name.parse::<FieldName>().unwrap_err().to_string(), message);
        let err = serde_json::from_value::<FieldName>(json!(name)).unwrap_err();
        assert_eq!(err.to_string(), message);
    }
}

#[test]
fn a_part_id_is_1_to_128_bytes_of_any_text_without_control_characters() {
    let two_byte_char_at_the_end = format!("{}\u{e9}", "i".repeat(126));
    for id in [
        "1",
        "post 1/caf\u{e9}",
        &"i".repeat(128),
        &two_byte_char_at_the_end,
    ] {
        let parsed: PartId = id.parse().unwrap();
        assert_eq!(parsed.to_string(), id);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), json!(id));
        assert_round_trips(&parsed);
    }
}

#[test]
fn a_bad_part_id_fails_with_an_error_that_does_not_repeat_it() {
    let two_byte_char_across_the_limit = format!("{}\u{e9}", "i".repeat(127));
    for id in [
        "",
        &"i".repeat(129),
        &two_byte_char_across_the_limit,
        "a\nb",
        "a\0",
        "\u{7f}",
        "\u{85}",
    ] {
        let message = "part id is invalid: use 1 to 128 bytes without control characters";
        assert_eq!(
            id.parse::<PartId>().unwrap_err().to_string(),
            message,
            "{id:?}"
        );
        let err = serde_json::from_value::<PartId>(json!(id)).unwrap_err();
        assert_eq!(err.to_string(), message, "{id:?}");
    }
}

#[test]
fn a_subject_round_trips_with_its_fields_and_parts_in_the_requests_order() {
    let subject = full_subject("hi");
    assert_round_trips(&subject);
    assert_round_trips(&Subject::default());

    let json = serde_json::to_string(&subject).unwrap();
    let read: Subject = serde_json::from_str(&json).unwrap();
    let names: Vec<_> = read.fields.iter().map(|f| f.name.as_str()).collect();
    let ids: Vec<_> = read.parts.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(names, ["name", "bio"]);
    assert_eq!(ids, ["p2", "p1", "p3"]);
}

#[test]
fn a_subject_with_a_bad_name_or_part_id_in_its_json_is_not_read() {
    let good = serde_json::to_value(full_subject("hi")).unwrap();
    for (pointer, bad) in [
        ("/fields/0/name", "a b"),
        ("/parts/0/id", ""),
        ("/parts/1/parent", "a\nb"),
    ] {
        let mut json = good.clone();
        *json.pointer_mut(pointer).unwrap() = json!(bad);
        assert!(
            serde_json::from_value::<Subject>(json).is_err(),
            "{pointer}"
        );
    }
}

#[test]
fn the_stored_tokens_of_the_subject_types_are_fixed() {
    for (value, kind, token) in [
        (
            AttributeValue::Integer(1),
            AttributeType::Integer,
            "integer",
        ),
        (AttributeValue::Number(0.5), AttributeType::Number, "number"),
        (
            AttributeValue::Boolean(true),
            AttributeType::Boolean,
            "boolean",
        ),
        (
            AttributeValue::Text("x".into()),
            AttributeType::Text,
            "text",
        ),
    ] {
        assert_eq!(value.kind(), kind);
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(token));
        assert_round_trips(&kind);
        let stored = serde_json::to_value(&value).unwrap();
        assert!(stored.get(token).is_some(), "{stored}");
    }
    assert_eq!(
        serde_json::to_value(AttributeValue::Number(0.1 + 0.2)).unwrap(),
        json!({"number": "0.30000000000000004"})
    );
    for (state, token) in [
        (ReadState::Fresh, "fresh"),
        (ReadState::Stopped, "stopped"),
        (ReadState::NotChecked, "not_checked"),
        (ReadState::Failed, "failed"),
        (ReadState::Stale, "stale"),
        (ReadState::Missing, "missing"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), json!(token));
        assert_round_trips(&state);
    }
    assert_eq!(
        serde_json::to_value(text_part("p", "x")).unwrap(),
        json!({"id": "p", "role": "post", "content": {"text": "x"}})
    );
    assert_eq!(
        serde_json::to_value(PartContent::Source("t".into())).unwrap(),
        json!({"source": "t"})
    );
}

#[test]
fn a_source_copy_round_trips_and_only_one_for_an_llm_judge_has_keys_for_labels_and_text() {
    let without_injection = SourceCopy {
        text: Some(CopiedText {
            text: "hi".into(),
            injection: None,
        }),
        ..llm_judge_copy("hi")
    };
    for copy in [llm_judge_copy("hi"), without_injection, rule_judge_copy()] {
        assert_round_trips(&copy);
    }

    let keys = |copy: SourceCopy| -> Vec<String> {
        let json = serde_json::to_value(copy).unwrap();
        json.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(keys(rule_judge_copy()), ["kind", "results"]);
    assert_eq!(
        keys(llm_judge_copy("hi")),
        ["kind", "labels", "results", "text"]
    );
}

#[test]
fn a_readings_times_survive_storage_bit_for_bit() {
    // Frame times of a 29.97 fps video: a parser that isn't exact changes only
    // some of them.
    for time in (0..10_000).map(|frame| f64::from(frame) * 1001.0 / 30_000.0) {
        let stored = CopiedReading {
            start: Some(time),
            end: Some(time),
            ..reading()
        };
        let json = serde_json::to_string(&stored).unwrap();
        let read: CopiedReading = serde_json::from_str(&json).unwrap();
        for read in [read.start, read.end] {
            assert_eq!(read.map(f64::to_bits), Some(time.to_bits()), "{json}");
        }
    }
}

#[test]
fn only_a_text_part_has_a_text_of_its_own() {
    assert_eq!(PartContent::Text("hi".into()).text(), Some("hi"));
    assert_eq!(PartContent::Text(String::new()).text(), Some(""));
    assert_eq!(PartContent::Source("task-1".into()).text(), None);
}

#[test]
fn a_subjects_content_hashes_cover_its_fields_and_text_parts_each_text_once() {
    let subject = Subject {
        fields: vec![field("name", "one"), field("bio", "two")],
        parts: vec![
            text_part("p1", "three"),
            text_part("p2", "one"),
            source_part("p3", "task-1"),
        ],
        attributes: BTreeMap::from([("a".into(), AttributeValue::Text("four".into()))]),
    };
    let expected: BTreeSet<_> = ["one", "two", "three"]
        .map(|text| TextOutput::still(text).content_hash())
        .into();
    assert_eq!(subject.content_hashes(), expected);
    assert_eq!(Subject::default().content_hashes(), BTreeSet::new());
}

#[test]
fn printing_a_subject_shows_names_ids_roles_and_sizes_but_no_text_or_attribute() {
    let subject = full_subject(MARKER);
    let mut printed = debug_forms(&subject).to_vec();
    printed.extend(subject.fields.iter().flat_map(|f| debug_forms(f)));
    printed.extend(subject.parts.iter().flat_map(|p| debug_forms(p)));
    printed.extend(subject.parts.iter().flat_map(|p| debug_forms(&p.content)));
    printed.extend(subject.attributes.values().flat_map(|a| debug_forms(a)));
    for text in &printed {
        for secret in [MARKER, "987654", "0.8125", "true"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    for shown in [
        "\"bio\"", "\"p1\"", "\"reply\"", "\"task-1\"", "Text(6 bytes)", "text: 6 bytes",
        "attributes: 4",
    ] {
        assert!(printed[0].contains(shown), "{shown} in {}", printed[0]);
    }
}

#[test]
fn printing_a_source_copy_shows_models_states_and_sizes_but_no_text_score_or_time() {
    let copy = llm_judge_copy(MARKER);
    let text = copy.text.clone().unwrap();
    let mut printed = debug_forms(&copy).to_vec();
    printed.extend(copy.results.iter().flat_map(|r| debug_forms(r)));
    printed.extend(copy.labels.iter().flat_map(|l| debug_forms(l)));
    printed.extend(debug_forms(&text));
    printed.extend(debug_forms(&reading()));
    for text in &printed {
        for secret in [MARKER, "0.8125", "1.0625", "2.0625"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    for shown in [
        "Video", "\"toxicity\"", "Stopped", "\"gate\"", "readings: 2", "labels: 1", "text: 6 bytes",
    ] {
        assert!(printed[0].contains(shown), "{shown} in {}", printed[0]);
    }
}

#[test]
fn the_size_counts_texts_part_ids_and_attributes_and_not_the_source_ids() {
    assert_eq!(Subject::default().size(), 0);
    // Two fields and two text parts; three part ids of 2 bytes; four names
    // that end in 4, 6, 9 and 8 bytes; 8 + 8 + 1 bytes and a text.
    let without_text = 3 * 2 + (4 + 6 + 9 + 8) + (8 + 8 + 1);
    for text in ["", "caf\u{e9}"] {
        let texts = (2 + 2 + 4 + 1) * text.len();
        assert_eq!(full_subject(text).size(), without_text + texts, "{text}");
    }
}
