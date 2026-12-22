use std::fmt;

use serde::{Deserialize, Serialize};

use super::FieldName;

/// One named text of a subject, such as a display name or a bio.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SubjectField {
    pub name: FieldName,
    pub text: String,
}

// The text is the caller's: only its size is shown.
impl fmt::Debug for SubjectField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, text } = self;
        f.debug_struct("SubjectField")
            .field("name", name)
            .field("text", &format_args!("{} bytes", text.len()))
            .finish()
    }
}
