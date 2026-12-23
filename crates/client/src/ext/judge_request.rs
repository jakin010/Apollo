use apollo_proto::attribute_value::Value;
use apollo_proto::part::Content;
use apollo_proto::{AttributeValue, JudgeRequest, Part, SubjectField, Timestamp};

/// A constructor and chainable setters for [`JudgeRequest`].
///
/// Start with [`subject`](Self::subject), then add the subject's fields and
/// parts in your order, which breaks ties in the review order:
///
/// ```
/// use apollo_client::{JudgeRequest, JudgeRequestExt, Timestamp};
/// let req = JudgeRequest::subject("profiles", "user-42")
///     .field("bio", "I paint boats.")
///     .text_part("post-1", "post", "My newest painting")
///     .created_at(Timestamp { seconds: 1_700_000_000, nanos: 0 })
///     .source("photo-1", "photo", "the id of a finished Classify task")
///     .parent("post-1")
///     .integer("followers", 12)
///     .request_id("user-42-v1")
///     .wait_seconds(30);
/// ```
pub trait JudgeRequestExt: Sized {
    /// The subject `subject_key`, judged by the configured judge `judge`.
    /// [`Client::delete_subject`](crate::Client::delete_subject) takes the
    /// same key.
    #[must_use]
    fn subject(judge: impl Into<String>, subject_key: impl Into<String>) -> Self;
    /// Add a text of the subject under a name the judge's policy declares.
    #[must_use]
    fn field(self, name: impl Into<String>, text: impl Into<String>) -> Self;
    /// Add a part with a text, such as a post or a comment. `id` is your own;
    /// `role` is one the judge's policy declares.
    #[must_use]
    fn text_part(
        self, id: impl Into<String>, role: impl Into<String>, text: impl Into<String>,
    ) -> Self;
    /// Add an image or a video as a part: `task_ref` is the id of its finished
    /// Classify task.
    #[must_use]
    fn source(
        self, id: impl Into<String>, role: impl Into<String>, task_ref: impl Into<String>,
    ) -> Self;
    /// The part added last belongs to the part `parent_id`. Does nothing
    /// before the first part.
    #[must_use]
    fn parent(self, parent_id: impl Into<String>) -> Self;
    /// When the part added last was made. Does nothing before the first part.
    #[must_use]
    fn created_at(self, at: Timestamp) -> Self;
    /// Set an attribute to an integer. As with the other attribute setters, a
    /// second value for a name replaces the first.
    #[must_use]
    fn integer(self, name: impl Into<String>, value: i64) -> Self;
    /// Set an attribute to a number.
    #[must_use]
    fn number(self, name: impl Into<String>, value: f64) -> Self;
    /// Set an attribute to true or false.
    #[must_use]
    fn boolean(self, name: impl Into<String>, value: bool) -> Self;
    /// Set an attribute to a text.
    #[must_use]
    fn text_attribute(self, name: impl Into<String>, value: impl Into<String>) -> Self;
    /// Add a metadata entry, echoed back on the task and in webhooks.
    #[must_use]
    fn metadata(self, key: impl Into<String>, value: impl Into<String>) -> Self;
    /// Add an entry that only webhooks return.
    #[must_use]
    fn passthrough(self, key: impl Into<String>, value: impl Into<String>) -> Self;
    /// Idempotency key: resubmitting with it returns the existing task. A
    /// repeat with other content, or whose task was deleted, is refused
    /// (`FAILED_PRECONDITION`).
    #[must_use]
    fn request_id(self, id: impl Into<String>) -> Self;
    /// Wait up to `secs` (at most 300) for the task to finish before returning.
    #[must_use]
    fn wait_seconds(self, secs: u32) -> Self;
    /// The task fails when it has not finished after `secs`. Unset or 0 is the
    /// judge's default.
    #[must_use]
    fn deadline_seconds(self, secs: u32) -> Self;
}

impl JudgeRequestExt for JudgeRequest {
    fn subject(judge: impl Into<String>, subject_key: impl Into<String>) -> Self {
        Self {
            judge: judge.into(),
            subject_key: subject_key.into(),
            ..Default::default()
        }
    }

    fn field(mut self, name: impl Into<String>, text: impl Into<String>) -> Self {
        self.fields.push(SubjectField {
            name: name.into(),
            text: text.into(),
        });
        self
    }

    fn text_part(
        self, id: impl Into<String>, role: impl Into<String>, text: impl Into<String>,
    ) -> Self {
        self.with_part(id.into(), role.into(), Content::Text(text.into()))
    }

    fn source(
        self, id: impl Into<String>, role: impl Into<String>, task_ref: impl Into<String>,
    ) -> Self {
        self.with_part(id.into(), role.into(), Content::TaskRef(task_ref.into()))
    }

    fn parent(mut self, parent_id: impl Into<String>) -> Self {
        if let Some(part) = self.parts.last_mut() {
            part.parent_id = parent_id.into();
        }
        self
    }

    fn created_at(mut self, at: Timestamp) -> Self {
        if let Some(part) = self.parts.last_mut() {
            part.created_at = Some(at);
        }
        self
    }

    fn integer(self, name: impl Into<String>, value: i64) -> Self {
        self.with_attribute(name.into(), Value::Integer(value))
    }

    fn number(self, name: impl Into<String>, value: f64) -> Self {
        self.with_attribute(name.into(), Value::Number(value))
    }

    fn boolean(self, name: impl Into<String>, value: bool) -> Self {
        self.with_attribute(name.into(), Value::Boolean(value))
    }

    fn text_attribute(self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.with_attribute(name.into(), Value::Text(value.into()))
    }

    fn metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    fn passthrough(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.passthrough.insert(key.into(), value.into());
        self
    }

    fn request_id(mut self, id: impl Into<String>) -> Self {
        self.request_id = id.into();
        self
    }

    fn wait_seconds(mut self, secs: u32) -> Self {
        self.wait_seconds = secs;
        self
    }

    fn deadline_seconds(mut self, secs: u32) -> Self {
        self.deadline_seconds = secs;
        self
    }
}

/// The shared parts of the [`JudgeRequestExt`] setters.
trait SubjectParts {
    fn with_part(self, id: String, role: String, content: Content) -> Self;
    fn with_attribute(self, name: String, value: Value) -> Self;
}

impl SubjectParts for JudgeRequest {
    fn with_part(mut self, id: String, role: String, content: Content) -> Self {
        self.parts.push(Part {
            id,
            role,
            content: Some(content),
            ..Default::default()
        });
        self
    }

    fn with_attribute(mut self, name: String, value: Value) -> Self {
        self.attributes
            .insert(name, AttributeValue { value: Some(value) });
        self
    }
}

// The messages have no `Debug`, so these compare with `assert!`.
#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const NOON: Timestamp = Timestamp {
        seconds: 1_700_000_000,
        nanos: 0,
    };

    fn attribute(value: Value) -> AttributeValue {
        AttributeValue { value: Some(value) }
    }

    #[test]
    fn a_request_with_every_setter_equals_the_literal_message() {
        let built = JudgeRequest::subject("profiles", "user-42")
            .field("name", "Sam")
            .field("bio", "I paint boats.")
            .text_part("z", "post", "My newest painting")
            .created_at(NOON)
            .source("a", "photo", "t-1")
            .parent("z")
            .integer("followers", 12)
            .number("ratio", 0.5)
            .boolean("verified", true)
            .text_attribute("country", "NL")
            .metadata("ref", "1")
            .passthrough("queue", "q")
            .request_id("r-1")
            .wait_seconds(30)
            .deadline_seconds(600);
        let literal = JudgeRequest {
            judge: "profiles".into(),
            subject_key: "user-42".into(),
            fields: vec![
                SubjectField {
                    name: "name".into(),
                    text: "Sam".into(),
                },
                SubjectField {
                    name: "bio".into(),
                    text: "I paint boats.".into(),
                },
            ],
            parts: vec![
                Part {
                    id: "z".into(),
                    role: "post".into(),
                    parent_id: String::new(),
                    created_at: Some(NOON),
                    content: Some(Content::Text("My newest painting".into())),
                },
                Part {
                    id: "a".into(),
                    role: "photo".into(),
                    parent_id: "z".into(),
                    created_at: None,
                    content: Some(Content::TaskRef("t-1".into())),
                },
            ],
            attributes: BTreeMap::from([
                ("followers".into(), attribute(Value::Integer(12))),
                ("ratio".into(), attribute(Value::Number(0.5))),
                ("verified".into(), attribute(Value::Boolean(true))),
                ("country".into(), attribute(Value::Text("NL".into()))),
            ]),
            metadata: BTreeMap::from([("ref".into(), "1".into())]),
            passthrough: BTreeMap::from([("queue".into(), "q".into())]),
            request_id: "r-1".into(),
            wait_seconds: 30,
            deadline_seconds: 600,
        };
        assert!(built == literal);
    }

    #[test]
    fn parent_and_created_at_change_only_the_part_added_last() {
        let req = JudgeRequest::subject("j", "k")
            .text_part("1", "post", "a")
            .text_part("2", "post", "b")
            .parent("1")
            .created_at(NOON)
            .text_part("3", "post", "c");
        let set: Vec<_> = req
            .parts
            .iter()
            .map(|p| (p.parent_id.as_str(), p.created_at))
            .collect();
        assert_eq!(set, [("", None), ("1", Some(NOON)), ("", None)]);
    }

    #[test]
    fn parent_and_created_at_do_nothing_before_the_first_part() {
        let plain = JudgeRequest::subject("j", "k").field("bio", "a");
        assert!(plain.clone().parent("1").created_at(NOON) == plain);
        let later = plain.clone().parent("1").created_at(NOON);
        assert!(later.source("1", "photo", "t") == plain.source("1", "photo", "t"));
    }

    #[test]
    fn a_second_value_for_an_attribute_replaces_the_first() {
        let req = JudgeRequest::subject("j", "k")
            .integer("a", 1)
            .text_attribute("a", "x");
        assert!(
            req.attributes == BTreeMap::from([("a".into(), attribute(Value::Text("x".into())))])
        );
    }
}
