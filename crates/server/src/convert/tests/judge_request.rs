use std::collections::BTreeMap;

use apollo_domain::subject::{AttributeValue, PartContent, Subject, SubjectField, SubjectPart};
use apollo_proto as pb;
use pb::attribute_value::Value;
use pb::part::Content;

use crate::convert::JudgeRequest;

/// In what no error and no `Debug` may show.
const MARKER: &str = "s3cret";

fn field(name: &str, text: &str) -> pb::SubjectField {
    pb::SubjectField {
        name: name.into(),
        text: text.into(),
    }
}

fn part(id: &str, content: Content) -> pb::Part {
    pb::Part {
        id: id.into(),
        role: "post".into(),
        content: Some(content),
        ..Default::default()
    }
}

fn strings(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// A request with every field set, all but its names, ids and numbers holding
/// [`MARKER`].
fn request() -> pb::JudgeRequest {
    let attributes = [
        ("s3cret integer", Value::Integer(-3)),
        ("s3cret number", Value::Number(0.5)),
        ("s3cret boolean", Value::Boolean(true)),
        ("s3cret text", Value::Text(MARKER.into())),
    ];
    pb::JudgeRequest {
        judge: "profiles".into(),
        subject_key: MARKER.into(),
        fields: vec![field("name", MARKER), field("bio", "")],
        parts: vec![
            pb::Part {
                role: MARKER.into(),
                ..part("p1", Content::Text(MARKER.into()))
            },
            pb::Part {
                parent_id: "p1".into(),
                created_at: Some(pb::Timestamp {
                    seconds: 100,
                    nanos: 7,
                }),
                ..part("p2", Content::TaskRef(MARKER.into()))
            },
        ],
        attributes: attributes
            .map(|(name, value)| (name.to_string(), pb::AttributeValue { value: Some(value) }))
            .into(),
        metadata: strings(&[("s3cret key", MARKER)]),
        passthrough: strings(&[("s3cret pass", MARKER)]),
        request_id: "r-1".into(),
        wait_seconds: 30,
        deadline_seconds: 60,
    }
}

/// The error of [`request`] after `change`, which repeats nothing of it.
#[track_caller]
fn refusal(change: impl FnOnce(&mut pb::JudgeRequest)) -> String {
    let mut request = request();
    change(&mut request);
    let error = JudgeRequest::try_from(request).unwrap_err();
    assert!(!error.contains(MARKER), "{error}");
    error
}

#[test]
fn a_request_converts_with_every_field_in_its_order() {
    let JudgeRequest {
        submission,
        wait_seconds,
    } = JudgeRequest::try_from(request()).unwrap();
    assert_eq!(wait_seconds, 30);
    assert_eq!(submission.judge.as_str(), "profiles");
    let key = apollo_engine::submit::SubjectKey::try_from(MARKER.to_string()).unwrap();
    assert!(submission.subject_key == key);
    assert_eq!(submission.request_id.as_deref(), Some("r-1"));
    assert_eq!(submission.deadline_seconds, Some(60));
    assert_eq!(submission.metadata, strings(&[("s3cret key", MARKER)]));
    assert_eq!(submission.passthrough, strings(&[("s3cret pass", MARKER)]));
    let expected = Subject {
        fields: [("name", MARKER), ("bio", "")]
            .map(|(name, text)| SubjectField {
                name: name.parse().unwrap(),
                text: text.into(),
            })
            .into(),
        parts: vec![
            SubjectPart {
                id: "p1".parse().unwrap(),
                role: MARKER.into(),
                parent: None,
                created_at: None,
                content: PartContent::Text(MARKER.into()),
            },
            SubjectPart {
                id: "p2".parse().unwrap(),
                role: "post".into(),
                parent: Some("p1".parse().unwrap()),
                created_at: Some(100),
                content: PartContent::Source(MARKER.into()),
            },
        ],
        attributes: [
            ("s3cret integer", AttributeValue::Integer(-3)),
            ("s3cret number", AttributeValue::Number(0.5)),
            ("s3cret boolean", AttributeValue::Boolean(true)),
            ("s3cret text", AttributeValue::Text(MARKER.into())),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into(),
    };
    assert!(submission.subject == expected);
}

#[test]
fn a_bad_judge_or_subject_key_is_refused_naming_the_field() {
    for judge in ["", "s3cret judge", &"j".repeat(65)] {
        assert_eq!(
            refusal(|r| r.judge = judge.into()),
            "`judge` is not a judge name: use 1 to 64 letters, digits, `.`, `_` or `-`"
        );
    }
    for (key, bytes) in [(String::new(), 0), ("k".repeat(257), 257)] {
        assert_eq!(
            refusal(|r| r.subject_key = key),
            format!("`subject_key` has {bytes} bytes, and needs 1 to 256")
        );
    }
    let mut longest = request();
    longest.subject_key = "k".repeat(256);
    assert!(JudgeRequest::try_from(longest).is_ok());
}

#[test]
fn a_bad_field_or_part_is_refused_by_its_place() {
    assert_eq!(
        refusal(|r| r.fields[1].name = "s3cret name".into()),
        "fields[1].name is not a field name: use 1 to 64 letters, digits, `.`, `_` or `-`"
    );
    assert_eq!(
        refusal(|r| r.parts[1].content = None),
        "parts[1] has no `text` or `task_ref`"
    );
    assert_eq!(
        refusal(|r| r.parts[1].content = Some(Content::TaskRef(String::new()))),
        "parts[1].task_ref is empty"
    );
    for parent in ["s3cret\n".to_string(), "s3cret".repeat(30)] {
        assert_eq!(
            refusal(|r| r.parts[1].parent_id = parent),
            "parts[1].parent_id names no part of the request"
        );
    }
}

#[test]
fn a_bad_part_id_is_shown_cut_and_escaped() {
    // The last `é` would end one byte past the limit.
    let split = format!("{}é", "x".repeat(127));
    for (id, shown) in [
        (String::new(), String::new()),
        ("a\nb\u{1b}[2J\0".into(), r"a\nb\u{1b}[2J\u{0}".to_string()),
        ("x".repeat(129), "x".repeat(128)),
        (split, "x".repeat(127)),
    ] {
        assert_eq!(
            refusal(|r| r.parts[1].id = id),
            format!(
                "parts[1].id (`{shown}`): part id is invalid: use 1 to 128 bytes without \
                 control characters"
            )
        );
    }
    let mut longest = request();
    longest.parts[1].id = "x".repeat(128);
    assert!(JudgeRequest::try_from(longest).is_ok());
}

#[test]
fn an_attribute_without_a_value_or_with_an_infinite_number_is_refused_by_its_place() {
    let set = |value: Option<Value>| {
        refusal(|r| {
            // Second in key order.
            let value = pb::AttributeValue { value };
            r.attributes.insert("s3cret integer".into(), value);
        })
    };
    assert_eq!(set(None), "`attributes[1]` (in key order) has no value");
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            set(Some(Value::Number(number))),
            "`attributes[1]` (in key order) must be a finite number"
        );
    }
}

#[test]
fn metadata_and_passthrough_over_a_limit_are_refused_each_by_its_name() {
    type Entries = fn(&mut pb::JudgeRequest) -> &mut BTreeMap<String, String>;
    let fields: [(&str, Entries); 2] = [
        ("metadata", |r| &mut r.metadata),
        ("passthrough", |r| &mut r.passthrough),
    ];
    for (name, entries) in fields {
        let many = (0..17).map(|i| (format!("k{i}"), String::new())).collect();
        assert_eq!(
            refusal(|r| *entries(r) = many),
            format!("`{name}` has 17 entries; at most 16 are allowed")
        );
        let long_key = strings(&[(&"s3cret".repeat(11), "")]);
        assert_eq!(
            refusal(|r| *entries(r) = long_key),
            format!("`{name}[0]` (in key order) has a key of 66 bytes; a key has 1 to 64")
        );
        let long_value = strings(&[(MARKER, &"s3cret".repeat(86))]);
        assert_eq!(
            refusal(|r| *entries(r) = long_value),
            format!("`{name}[0]` (in key order) has a value of 516 bytes; a value has at most 512")
        );
    }
}

#[test]
fn a_long_request_id_or_wait_is_refused() {
    assert_eq!(
        refusal(|r| r.request_id = "r".repeat(129)),
        "`request_id` is over 128 bytes"
    );
    assert_eq!(
        refusal(|r| r.wait_seconds = 301),
        "`wait_seconds` is 301; at most 300 is allowed"
    );
}

#[test]
fn debug_of_a_request_shows_nothing_of_the_subject() {
    let request = JudgeRequest::try_from(request()).unwrap();
    for shown in [format!("{request:?}"), format!("{request:#?}")] {
        assert!(!shown.contains(MARKER), "{shown}");
    }
}
