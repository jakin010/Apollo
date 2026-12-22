use std::fmt;

use serde::{Deserialize, Serialize};

use super::PartId;

/// One item of a subject, such as a post, a reply or a photo.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SubjectPart {
    pub id: PartId,
    /// What the part is to the subject; the policy declares the roles.
    pub role: String,
    /// The part this one belongs to or answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<PartId>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    pub content: PartContent,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartContent {
    Text(String),
    /// The id of the Classify task whose results stand for the part.
    Source(String),
}

impl PartContent {
    /// The part's own text; `None` when a task's results stand for it.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Source(_) => None,
        }
    }
}

impl fmt::Debug for SubjectPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            id,
            role,
            parent,
            created_at,
            content,
        } = self;
        f.debug_struct("SubjectPart")
            .field("id", id)
            .field("role", role)
            .field("parent", parent)
            .field("created_at", created_at)
            .field("content", content)
            .finish()
    }
}

// The text is the caller's: only its size is shown.
impl fmt::Debug for PartContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f
                .debug_tuple("Text")
                .field(&format_args!("{} bytes", text.len()))
                .finish(),
            Self::Source(task_id) => f.debug_tuple("Source").field(task_id).finish(),
        }
    }
}
