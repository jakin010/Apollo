use std::collections::BTreeSet;
use std::fmt;

use apollo_domain::Input;
use apollo_domain::subject::Subject;

use crate::error::{Result, StorageError};

/// What a task runs over: a Classify's input, or what a Judge is asked about.
///
/// An input is stored as its own JSON, which is tagged by its variant, and a
/// subject under the tag `Subject`. So `Input` can never have a variant of that
/// name.
#[derive(Clone, PartialEq)]
pub enum TaskSpec {
    Input(Input),
    Subject(Subject),
}

/// How a stored subject starts.
const SUBJECT_TAG: &str = r#"{"Subject":"#;

impl TaskSpec {
    /// The input; `None` for a subject.
    pub fn as_input(&self) -> Option<&Input> {
        match self {
            Self::Input(input) => Some(input),
            Self::Subject(_) => None,
        }
    }

    /// The stored `spec_json` of the task `task_id` read back.
    pub(crate) fn from_stored(task_id: &str, json: &str) -> Result<Self> {
        match json.strip_prefix(SUBJECT_TAG) {
            Some(subject) => subject
                .strip_suffix('}')
                .and_then(|subject| serde_json::from_str(subject).ok())
                .map(Self::Subject)
                .ok_or_else(|| StorageError::unreadable(task_id, "subject")),
            None => serde_json::from_str(json)
                .map(Self::Input)
                .map_err(|_| StorageError::unreadable(task_id, "input")),
        }
    }

    /// The [`Subject::content_hashes`] of the stored `spec_json` of the task
    /// `task_id`; none for an input. One that can't be read has none either and
    /// is logged, so that it never stops a delete.
    pub(crate) fn stored_content_hashes(task_id: &str, json: &str) -> BTreeSet<String> {
        match Self::from_stored(task_id, json) {
            Ok(Self::Subject(subject)) => subject.content_hashes(),
            Ok(Self::Input(_)) => BTreeSet::new(),
            Err(_) => {
                tracing::warn!(
                    task = %task_id,
                    "the stored input of a task being deleted can't be read; \
                     cache entries of its texts may stay"
                );
                BTreeSet::new()
            }
        }
    }

    pub(crate) fn to_json(&self) -> Result<String> {
        Ok(match self {
            Self::Input(input) => serde_json::to_string(input)?,
            Self::Subject(subject) => {
                format!("{SUBJECT_TAG}{}}}", serde_json::to_string(subject)?)
            }
        })
    }
}

impl From<Input> for TaskSpec {
    fn from(input: Input) -> Self {
        Self::Input(input)
    }
}

impl From<Subject> for TaskSpec {
    fn from(subject: Subject) -> Self {
        Self::Subject(subject)
    }
}

// Both show names, ids and sizes, never the caller's texts.
impl fmt::Debug for TaskSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Subject(subject) => subject.fmt(f),
            Self::Input(input) => input.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use apollo_domain::subject::{AttributeValue, PartContent, SubjectField, SubjectPart};
    use apollo_domain::{MediaKind, Url};

    use super::*;

    fn subject() -> Subject {
        Subject {
            fields: vec![SubjectField {
                name: "bio".parse().unwrap(),
                text: "s3cret bio".into(),
            }],
            parts: vec![
                SubjectPart {
                    id: "post-1".parse().unwrap(),
                    role: "post".into(),
                    parent: None,
                    created_at: Some(7),
                    content: PartContent::Text("s3cret post".into()),
                },
                SubjectPart {
                    id: "photo-1".parse().unwrap(),
                    role: "photo".into(),
                    parent: Some("post-1".parse().unwrap()),
                    created_at: None,
                    content: PartContent::Source("t1".into()),
                },
            ],
            attributes: BTreeMap::from([
                ("age".into(), AttributeValue::Integer(48_151)),
                (
                    "ratio".into(),
                    AttributeValue::Number(0.999_999_999_999_999_9),
                ),
                ("sum".into(), AttributeValue::Number(0.1 + 0.2)),
                ("city".into(), AttributeValue::Text("s3cret city".into())),
            ]),
        }
    }

    #[test]
    fn an_input_of_every_kind_keeps_its_stored_json() {
        let url = |fallback: Option<&str>| Url {
            main: "https://example.com/a".into(),
            fallback: fallback.map(str::to_string),
        };
        for (input, json) in [
            (
                Input::Image(url(Some("https://example.com/b"))),
                r#"{"Image":{"main":"https://example.com/a","fallback":"https://example.com/b"}}"#,
            ),
            (
                Input::Video(url(None)),
                r#"{"Video":{"main":"https://example.com/a","fallback":null}}"#,
            ),
            (
                Input::Audio(url(None)),
                r#"{"Audio":{"main":"https://example.com/a","fallback":null}}"#,
            ),
            (Input::Text("Subject".into()), r#"{"Text":"Subject"}"#),
            (Input::Text(String::new()), r#"{"Text":""}"#),
            (
                Input::Bytes {
                    path: "uploads/abc".into(),
                    kind: MediaKind::Image,
                },
                r#"{"Bytes":{"path":"uploads/abc","kind":"image"}}"#,
            ),
        ] {
            let spec = TaskSpec::from(input);
            assert_eq!(spec.to_json().unwrap(), json);
            assert_eq!(TaskSpec::from_stored("x", json).unwrap(), spec);
        }
    }

    #[test]
    fn a_subject_is_stored_under_its_own_tag_also_when_empty() {
        for subject in [subject(), Subject::default()] {
            let spec = TaskSpec::from(subject);
            let json = spec.to_json().unwrap();
            assert!(json.starts_with(r#"{"Subject":{"fields":["#), "{json}");
            serde_json::from_str::<serde_json::Value>(&json).unwrap();
            assert_eq!(TaskSpec::from_stored("x", &json).unwrap(), spec);
            assert_eq!(spec.as_input(), None);
        }
    }

    #[test]
    fn an_unreadable_spec_is_named_without_its_text() {
        for (json, message) in [
            (
                r#"{"Subject":{"fields":"s3cret"}}"#,
                "task `x`: its stored subject can't be read",
            ),
            (
                r#"{"Subject":{"fields":[{"name":"s3c"#,
                "task `x`: its stored subject can't be read",
            ),
            (
                r#"{"Text":["s3cret"]}"#,
                "task `x`: its stored input can't be read",
            ),
        ] {
            let error = TaskSpec::from_stored("x", json).unwrap_err();
            assert!(
                matches!(&error, StorageError::Corrupt(m) if m == message),
                "{error}"
            );
        }
    }

    #[test]
    fn only_a_readable_subject_has_content_hashes() {
        let hashes = |json: &str| TaskSpec::stored_content_hashes("x", json);
        let stored = TaskSpec::from(subject()).to_json().unwrap();
        let expected = subject().content_hashes();
        assert_eq!(expected.len(), 2);
        assert_eq!(hashes(&stored), expected);
        for json in [
            r#"{"Text":"t"}"#,
            r#"{"Subject":{"fields":[{"na"#,
            "not JSON",
        ] {
            assert_eq!(hashes(json), BTreeSet::new(), "{json}");
        }
    }

    #[test]
    fn debug_shows_no_text_and_no_attribute() {
        let spec = TaskSpec::from(subject());
        for shown in [format!("{spec:?}"), format!("{spec:#?}")] {
            assert!(shown.contains("post-1"), "{shown}");
            for hidden in ["s3cret", "48151", "0.99", "0.3", "city"] {
                assert!(!shown.contains(hidden), "`{hidden}` in {shown}");
            }
        }
        let shown = format!("{:?}", TaskSpec::from(Input::Text("s3cret".into())));
        assert_eq!(shown, "Text(6 bytes)");
    }
}
