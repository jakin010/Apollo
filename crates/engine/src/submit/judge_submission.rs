use std::collections::BTreeMap;
use std::fmt;

use apollo_domain::privacy::{KeyedHash, SubjectSecret};
use apollo_domain::subject::{AttributeValue, JudgeName, PartContent, Subject};

use super::SubjectKey;
use super::canonical::Canonical;

/// A Judge request whose shape was checked. What the judge's policy says of
/// it is checked as it is submitted.
pub struct JudgeSubmission {
    pub judge: JudgeName,
    pub subject_key: SubjectKey,
    pub subject: Subject,
    pub metadata: BTreeMap<String, String>,
    /// Echoed in webhooks only.
    pub passthrough: BTreeMap<String, String>,
    /// The client's idempotency key.
    pub request_id: Option<String>,
    /// `None` and 0 ask for the judge's default.
    pub deadline_seconds: Option<u32>,
}

impl JudgeSubmission {
    /// The hash, keyed with `secret`, that tells a repeat of a `request_id`
    /// from a conflicting request. It covers every field but `request_id`
    /// itself, and not the policy, so a repeat after a reload stays one.
    pub(crate) fn request_hash(&self, secret: &SubjectSecret) -> KeyedHash {
        let Self {
            judge,
            subject_key,
            subject:
                Subject {
                    fields,
                    parts,
                    attributes,
                },
            metadata,
            passthrough,
            request_id: _,
            deadline_seconds,
        } = self;
        let mut canonical = Canonical::new(b"apollo judge request 1\0");
        canonical.field("judge", judge.as_str().as_bytes());
        canonical.field("subject_key", subject_key.as_str().as_bytes());
        canonical.count("fields", fields.len());
        for field in fields {
            canonical.field("name", field.name.as_str().as_bytes());
            canonical.field("text", field.text.as_bytes());
        }
        canonical.count("attributes", attributes.len());
        for (name, value) in attributes {
            canonical.field("name", name.as_bytes());
            match value {
                AttributeValue::Integer(value) => canonical.field("integer", &value.to_be_bytes()),
                AttributeValue::Number(value) => canonical.field("number", &value.to_be_bytes()),
                AttributeValue::Boolean(value) => canonical.field("boolean", &[u8::from(*value)]),
                AttributeValue::Text(value) => canonical.field("text", value.as_bytes()),
            }
        }
        canonical.count("parts", parts.len());
        for part in parts {
            canonical.field("id", part.id.as_str().as_bytes());
            let parent = part.parent.as_ref();
            canonical.option("parent", parent.map(|parent| parent.as_str().as_bytes()));
            canonical.field("role", part.role.as_bytes());
            let created_at = part.created_at.map(i64::to_be_bytes);
            canonical.option("created_at", created_at.as_ref().map(<[u8; 8]>::as_slice));
            match &part.content {
                PartContent::Text(text) => canonical.field("text", text.as_bytes()),
                PartContent::Source(task_id) => canonical.field("task_ref", task_id.as_bytes()),
            }
        }
        canonical.entries("metadata", metadata);
        canonical.entries("passthrough", passthrough);
        let deadline = deadline_seconds.unwrap_or(0);
        canonical.field("deadline_seconds", &deadline.to_be_bytes());
        secret.request_hash(&canonical.into_bytes())
    }
}

// All of it is the caller's: only numbers of entries are shown.
impl fmt::Debug for JudgeSubmission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JudgeSubmission")
            .field("fields", &self.subject.fields.len())
            .field("parts", &self.subject.parts.len())
            .field("attributes", &self.subject.attributes.len())
            .field("metadata", &self.metadata.len())
            .field("passthrough", &self.passthrough.len())
            .finish_non_exhaustive()
    }
}
