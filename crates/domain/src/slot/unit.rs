use serde::{Deserialize, Serialize};

/// What a step runs over: one part of the task's input, or one named field of
/// a subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Unit {
    /// The input's part by index; a single image or text is part 0.
    Part(u32),
    /// The field by its index in the policy's `fields`; `Task::field_names`
    /// has the names.
    Field(u32),
}
