use crate::error::{Result, StorageError};

/// What freeing a held task ([`LineStore::free`](crate::LineStore::free)) came
/// to. Only [`Freed`](Self::Freed) wrote anything. When several of the others
/// hold, it is the first of them.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreeEnd {
    /// The task waits again.
    Freed,
    /// The claim isn't that token any more, the task isn't running, or a claim
    /// that should have lapsed was renewed.
    NotHeld,
    /// A hand-over of a task whose cancel was requested: its holder finishes
    /// it.
    CancelRequested,
    /// It would be the third crash in a row: the caller finishes the task as
    /// failed, with the same token.
    ThirdCrash,
}

impl FreeEnd {
    /// From the word the statements of both databases answer with.
    pub(crate) fn from_stored(word: &str) -> Result<Self> {
        match word {
            "freed" => Ok(Self::Freed),
            "not_held" => Ok(Self::NotHeld),
            "cancel_requested" => Ok(Self::CancelRequested),
            "third_crash" => Ok(Self::ThirdCrash),
            _ => Err(StorageError::Corrupt(format!(
                "the end `{word}` of freeing a task"
            ))),
        }
    }
}
