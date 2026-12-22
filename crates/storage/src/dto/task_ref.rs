use apollo_domain::subject::SourceCopy;

use crate::error::{Result, StorageError};
use crate::ext::StoredIntExt;

/// A source of a Judge task: the Classify task one part of its subject refers
/// to, and what the judge keeps of it.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRef {
    /// The part's index in the request.
    pub part: u32,
    pub source_id: String,
    /// `None` when the source was deleted.
    pub copy: Option<SourceCopy>,
}

impl TaskRef {
    /// The `part`, `source_id` and `copy_json` stored for the task `task_id`
    /// read back.
    pub(crate) fn from_stored(
        task_id: &str, part: i64, source_id: String, copy_json: Option<&str>,
    ) -> Result<Self> {
        Ok(Self {
            part: part.stored()?,
            source_id,
            copy: copy_json
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| StorageError::unreadable(task_id, "copy of a source"))?,
        })
    }

    pub(crate) fn copy_json(&self) -> Result<Option<String>> {
        Ok(self.copy.as_ref().map(serde_json::to_string).transpose()?)
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::MediaKind;
    use apollo_domain::subject::CopiedText;

    use super::*;

    #[test]
    fn debug_shows_the_source_and_not_what_was_copied() {
        let source = TaskRef {
            part: 3,
            source_id: "t1".into(),
            copy: Some(SourceCopy {
                kind: MediaKind::Image,
                results: Vec::new(),
                labels: Vec::new(),
                text: Some(CopiedText {
                    text: "s3cret".into(),
                    injection: None,
                }),
            }),
        };
        let shown = format!("{source:?}");
        assert!(
            shown.starts_with(r#"TaskRef { part: 3, source_id: "t1", copy: Some("#),
            "{shown}"
        );
        assert!(!shown.contains("s3cret"), "{shown}");
    }
}
