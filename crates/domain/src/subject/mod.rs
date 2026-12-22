//! What a Judge request describes: a subject with its fields, parts and
//! attributes, the names they go by, and what is kept of each source.

mod attribute_value;
mod field_name;
mod judge_name;
mod part_id;
mod read_state;
mod source_copy;
mod subject;
mod subject_field;
mod subject_part;

#[cfg(test)]
mod tests;

pub use attribute_value::{AttributeType, AttributeValue};
pub use field_name::{FieldName, ParseFieldNameError};
pub use judge_name::{JudgeName, ParseJudgeNameError};
pub use part_id::{ParsePartIdError, PartId};
pub use read_state::ReadState;
pub use source_copy::{CopiedLabel, CopiedReading, CopiedResult, CopiedText, SourceCopy};
pub use subject::Subject;
pub use subject_field::SubjectField;
pub use subject_part::{PartContent, SubjectPart};
