use serde::{Deserialize, Serialize};

/// What a plan runs over: one part of the task's input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Unit {
    /// The input's part by index; a single image or text is part 0.
    Part(u32),
}
